//! Estado do uso diário por aba: seleção de texto, links e
//! informações da página visível, texto de OCR em memória e a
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
    /// Última informação de página lida (texto/perm/links).
    pub info: Option<(PathBuf, PageTextInfo)>,
    /// Pedidos de informação em andamento, para não repetir.
    pub info_requested: HashSet<(PathBuf, i32)>,
    /// Links por página já lidos (cache pequeno da aba).
    pub links: Vec<(PathBuf, i32, Vec<PageLink>)>,
    /// Link sob o mouse: (página, retângulo em pontos).
    pub hover_link: Option<(i32, crate::page_ops::PageRect)>,
    /// Texto reconhecido por OCR, por documento/página.
    pub ocr: HashMap<(PathBuf, i32), OcrPage>,
    /// Páginas em que a pessoa dispensou a oferta de OCR.
    pub ocr_dismissed: HashSet<(PathBuf, i32)>,
    /// Cancelamento do OCR em andamento, se houver.
    pub ocr_cancel: Option<Arc<AtomicBool>>,
}

impl DailyState {
    pub fn clear_document(&mut self) {
        self.selection = None;
        self.selection_path = None;
        self.info = None;
        self.info_requested.clear();
        self.links.clear();
        self.hover_link = None;
        // OCR e dispensas são por caminho: trocar de documento na
        // mesma aba não apaga o reconhecimento do anterior se a
        // pessoa voltar a ele; fechar a aba descarta com o estado.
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
}
