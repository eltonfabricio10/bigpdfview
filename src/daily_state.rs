//! Estado do uso diário por aba: seleção de texto, links e
//! informações das páginas visíveis, texto de OCR em memória e a
//! oferta de OCR (mostrada uma vez por página, dispensável).
//! Nada disto vai para o disco: fechar a aba descarta tudo.

use crate::ocr::OcrPage;
use crate::page_ops::{PageLink, PageTextInfo};
use crate::selection::TextSelection;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

#[derive(Default)]
pub struct DailyState {
    pub selection: Option<TextSelection>,
    /// Documento da seleção (trocar de documento limpa).
    pub selection_path: Option<PathBuf>,
    /// Informações já lidas por página (texto/perm/links). Por
    /// página, não só a atual: no modo contínuo a resposta da
    /// página vizinha chega antes de ela virar a atual, e a oferta
    /// de OCR/permissão dela não pode se perder (era o banner que
    /// nunca aparecia no contínuo).
    pub infos: Vec<(PathBuf, PageTextInfo)>,
    /// Pedidos de informação em andamento, para não repetir.
    pub info_requested: HashSet<(PathBuf, i32)>,
    /// Links por página já lidos (cache pequeno da aba).
    pub links: Vec<(PathBuf, i32, Vec<PageLink>)>,
    /// Link sob o mouse: (página, retângulo em pontos).
    pub hover_link: Option<(i32, crate::page_ops::PageRect)>,
    /// Texto reconhecido por OCR, por documento/página.
    pub ocr: HashMap<(PathBuf, i32), OcrPage>,
    /// Ordem de chegada do OCR, para despejar o mais antigo.
    ocr_order: Vec<(PathBuf, i32)>,
    /// Páginas em que a pessoa dispensou a oferta de OCR.
    pub ocr_dismissed: HashSet<(PathBuf, i32)>,
    /// Ordem das dispensas, para despejar a mais antiga.
    ocr_dismissed_order: Vec<(PathBuf, i32)>,
    /// Cancelamento do OCR em andamento, se houver.
    pub ocr_cancel: Option<Arc<AtomicBool>>,
    /// Página do OCR em andamento (o banner nomeia ela, não a
    /// página para onde a pessoa navegou no meio).
    pub ocr_page: Option<i32>,
}

impl DailyState {
    pub fn clear_document(&mut self) {
        self.selection = None;
        self.selection_path = None;
        self.infos.clear();
        self.info_requested.clear();
        self.links.clear();
        self.hover_link = None;
        // OCR e dispensas são por caminho: trocar de documento na
        // mesma aba não apaga o reconhecimento do anterior se a
        // pessoa voltar a ele; fechar a aba descarta com o estado.
    }

    pub fn info_for(&self, path: &Path, page_index: i32) -> Option<&PageTextInfo> {
        self.infos
            .iter()
            .find(|(entry_path, info)| {
                entry_path.as_path() == path && info.page_index == page_index
            })
            .map(|(_, info)| info)
    }

    pub fn store_info(&mut self, path: PathBuf, info: PageTextInfo) {
        self.infos.retain(|(entry_path, entry)| {
            !(entry_path == &path && entry.page_index == info.page_index)
        });
        self.infos.push((path, info));
        // Cache pequeno: só as páginas recentes importam.
        while self.infos.len() > 16 {
            self.infos.remove(0);
        }
    }

    /// Permissão de cópia já conhecida deste documento (é do
    /// documento inteiro, qualquer página lida responde):
    /// `Some(true)` proibida, `Some(false)` permitida, `None`
    /// ainda não se sabe — quem vai copiar/OCR/extrair precisa
    /// conferir antes, nunca presumir permitido.
    pub fn copy_denied(&self, path: &Path) -> Option<bool> {
        self.infos
            .iter()
            .find(|(entry_path, _)| entry_path.as_path() == path)
            .map(|(_, info)| !info.copy_allowed)
    }

    pub fn links_for(&self, path: &Path, page_index: i32) -> Option<&[PageLink]> {
        self.links
            .iter()
            .find(|(entry_path, entry_page, _)| {
                entry_path.as_path() == path && *entry_page == page_index
            })
            .map(|(_, _, links)| links.as_slice())
    }

    pub fn store_links(&mut self, path: PathBuf, page_index: i32, links: Vec<PageLink>) {
        self.links.retain(|(entry_path, entry_page, _)| {
            !(entry_path == &path && *entry_page == page_index)
        });
        self.links.push((path, page_index, links));
        // Cache pequeno: só as páginas recentes importam.
        while self.links.len() > 8 {
            self.links.remove(0);
        }
    }

    pub fn ocr_for(&self, path: &Path, page_index: i32) -> Option<&OcrPage> {
        self.ocr.get(&(path.to_path_buf(), page_index))
    }

    /// Guarda o OCR de uma página com teto: documento escaneado
    /// de milhares de páginas não acumula texto sem limite na aba
    /// (cada página reconhecida guarda palavras e retângulos).
    pub fn store_ocr(&mut self, path: PathBuf, page_index: i32, page: OcrPage) {
        let key = (path, page_index);
        self.ocr_order.retain(|entry| entry != &key);
        self.ocr_order.push(key.clone());
        self.ocr.insert(key, page);
        while self.ocr_order.len() > 64 {
            let oldest = self.ocr_order.remove(0);
            self.ocr.remove(&oldest);
        }
    }

    /// Dispensa a oferta de OCR numa página, com teto: rolar um
    /// documento de 20 mil páginas dispensando não vira conjunto
    /// sem limite.
    pub fn dismiss_ocr(&mut self, path: PathBuf, page_index: i32) {
        let key = (path, page_index);
        if self.ocr_dismissed.insert(key.clone()) {
            self.ocr_dismissed_order.push(key);
            while self.ocr_dismissed_order.len() > 512 {
                let oldest = self.ocr_dismissed_order.remove(0);
                self.ocr_dismissed.remove(&oldest);
            }
        }
    }

    /// Marca pedido de informação em andamento, com teto: se o
    /// conjunto encher (respostas que nunca voltaram), limpa — o
    /// pior caso é pedir de novo, e o serviço funde duplicados.
    pub fn mark_info_requested(&mut self, path: PathBuf, page_index: i32) {
        if self.info_requested.len() >= 64 {
            self.info_requested.clear();
        }
        self.info_requested.insert((path, page_index));
    }
}

#[cfg(test)]
mod tests {
    use super::DailyState;
    use crate::page_ops::PageTextInfo;
    use std::path::PathBuf;

    fn info(page_index: i32, copy_allowed: bool) -> PageTextInfo {
        PageTextInfo {
            page_index,
            has_text: false,
            needs_ocr: true,
            copy_allowed,
            links: Vec::new(),
        }
    }

    #[test]
    fn info_is_kept_per_page_for_continuous_mode() {
        // A resposta da página vizinha (ainda não atual) fica
        // guardada: quando ela virar a atual, banner e permissão
        // já estão aqui, sem novo pedido.
        let mut daily = DailyState::default();
        let path = PathBuf::from("/tmp/escaneado.pdf");
        daily.store_info(path.clone(), info(1, true));
        daily.store_info(path.clone(), info(2, true));
        assert!(daily.info_for(&path, 1).is_some_and(|info| info.needs_ocr));
        assert!(daily.info_for(&path, 2).is_some());
        assert!(daily.info_for(&path, 0).is_none());
        assert_eq!(daily.copy_denied(&path), Some(false));
        assert_eq!(daily.copy_denied(&PathBuf::from("/tmp/outro.pdf")), None);
        // Releitura da mesma página substitui, não duplica.
        daily.store_info(path.clone(), info(1, false));
        assert_eq!(daily.infos.len(), 2);
    }
}
