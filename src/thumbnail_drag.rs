//! Arrastar uma miniatura para fora da janela soltando um PDF
//! de uma página só (gerenciador de arquivos, e-mail, outra
//! conversa). A página é extraída fiel, pelo mesmo caminho de
//! "Extrair páginas", para um temporário privado.
//!
//! O GTK pede o conteúdo no começo do arrasto, sem esperar:
//! extrair ali congelaria a tela. Então a extração começa no
//! hover com pausa (passar o mouse rolando a barra não dispara
//! nada) e o arrasto só começa com o arquivo pronto; sem ele,
//! avisa e a pessoa arrasta de novo em instantes. Nunca solta
//! caminho para arquivo que ainda não existe.
//!
//! Permissão: cópia proibida não arrasta (mesmo aviso de
//! sempre); documento com senha também não — o PDF extraído
//! perderia a proteção sem o aviso que "Extrair páginas" dá,
//! então o caminho dele continua sendo aquele diálogo.

use crate::app::ViewerController;
use crate::i18n::{tr, trf};
use gtk4 as gtk;
use gtk4::prelude::*;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

/// Quem resolve um item da barra para (aba ativa, documento,
/// página) no momento do gesto — item reciclado muda de página.
pub(crate) type DragResolver =
    Rc<dyn Fn(&gtk::Box) -> Option<(Rc<ViewerController>, PathBuf, i32)>>;

type Key = (PathBuf, i32, Option<(u128, u64)>);

struct Ready {
    key: Key,
    // A pasta privada vive enquanto o arquivo pode ser solto;
    // trocar de página preparada apaga a anterior.
    _dir: crate::temp_file::PrivateTempDir,
    file: PathBuf,
}

#[derive(Default)]
struct State {
    ready: Option<Ready>,
    preparing: Option<Key>,
    failed: Option<(Key, String)>,
    hover_generation: u64,
}

#[derive(Clone, Default)]
pub(crate) struct ThumbnailDrag {
    state: Rc<RefCell<State>>,
}

impl ThumbnailDrag {
    /// Liga arrasto e hover num item da barra de miniaturas.
    pub(crate) fn attach(&self, content: &gtk::Box, resolve: DragResolver) {
        let source = gtk::DragSource::new();
        source.set_actions(gtk::gdk::DragAction::COPY);
        {
            let drag = self.clone();
            let content = content.clone();
            let resolve = resolve.clone();
            source.connect_prepare(move |_, _, _| drag.prepare(&content, &resolve));
        }
        content.add_controller(source);

        let motion = gtk::EventControllerMotion::new();
        {
            let drag = self.clone();
            let content = content.clone();
            motion.connect_enter(move |_, _, _| {
                let generation = {
                    let mut state = drag.state.borrow_mut();
                    state.hover_generation = state.hover_generation.wrapping_add(1);
                    state.hover_generation
                };
                let drag = drag.clone();
                let content = content.clone();
                let resolve = resolve.clone();
                // Pausa antes de preparar: rolar a barra com o
                // mouse por cima não extrai página nenhuma.
                gtk::glib::timeout_add_local_once(Duration::from_millis(350), move || {
                    if drag.state.borrow().hover_generation != generation {
                        return;
                    }
                    if let Some((controller, path, page_index)) = resolve(&content) {
                        drag.prepare_page(&controller, path, page_index, false);
                    }
                });
            });
        }
        {
            let drag = self.clone();
            motion.connect_leave(move |_| {
                let mut state = drag.state.borrow_mut();
                state.hover_generation = state.hover_generation.wrapping_add(1);
            });
        }
        content.add_controller(motion);
    }

    fn key_for(path: &Path, page_index: i32) -> Key {
        (
            path.to_path_buf(),
            page_index,
            crate::cache::file_fingerprint(path),
        )
    }

    /// Começo do arrasto: só solta arquivo pronto e conferido.
    fn prepare(
        &self,
        content: &gtk::Box,
        resolve: &DragResolver,
    ) -> Option<gtk::gdk::ContentProvider> {
        let (controller, path, page_index) = resolve(content)?;
        let daily = controller.runtime.daily.borrow();
        if daily.copy_denied(&path) == Some(true) {
            drop(daily);
            crate::page_interaction::show_copy_denied(&controller);
            return None;
        }
        if daily.document_encrypted(&path) == Some(true) {
            drop(daily);
            controller.show_toast(&tr(
                "This document is password-protected, so its pages cannot be dragged out. Use Extract pages, which warns about the protection.",
            ));
            return None;
        }
        let known_allowed = daily.ocr_cache_allowed(&path) == Some(true);
        drop(daily);
        if !known_allowed {
            // Permissão ainda não conferida: confere pelo
            // caminho de sempre e prepara; arrastar de novo solta.
            let drag = self.clone();
            let page = page_index;
            crate::page_interaction::with_copy_permission(
                &controller,
                path.clone(),
                page_index,
                move |controller| {
                    if controller.runtime.daily.borrow().document_encrypted(&path) == Some(true) {
                        controller.show_toast(&tr(
                            "This document is password-protected, so its pages cannot be dragged out. Use Extract pages, which warns about the protection.",
                        ));
                        return;
                    }
                    drag.prepare_page(controller, path.clone(), page, true);
                },
            );
            return None;
        }
        let key = Self::key_for(&path, page_index);
        {
            let state = self.state.borrow();
            if let Some(ready) = &state.ready {
                if ready.key == key && ready.file.is_file() {
                    let file = gtk::gio::File::for_path(&ready.file);
                    let list = gtk::gdk::FileList::from_array(&[file]);
                    return Some(gtk::gdk::ContentProvider::for_value(&list.to_value()));
                }
            }
            if state.preparing.as_ref() == Some(&key) {
                controller.show_toast(&trf(
                    "Preparing page {page}… try dragging again in a moment.",
                    &[("page", (page_index + 1).to_string())],
                ));
                return None;
            }
        }
        let failed = self.state.borrow_mut().failed.take();
        if let Some((failed_key, message)) = failed {
            if failed_key == key {
                controller.show_error_dialog(&tr("Could not extract the page"), &message);
                return None;
            }
        }
        self.prepare_page(&controller, path, page_index, true);
        None
    }

    /// Extrai a página em segundo plano para o temporário
    /// privado. `announce` avisa para arrastar de novo (gesto
    /// explícito); no hover é silencioso.
    fn prepare_page(
        &self,
        controller: &Rc<ViewerController>,
        path: PathBuf,
        page_index: i32,
        announce: bool,
    ) {
        if controller.runtime.daily.borrow().ocr_cache_allowed(&path) != Some(true) {
            return;
        }
        let key = Self::key_for(&path, page_index);
        {
            let mut state = self.state.borrow_mut();
            if state.ready.as_ref().is_some_and(|ready| ready.key == key)
                || state.preparing.as_ref() == Some(&key)
            {
                if announce {
                    controller.show_toast(&trf(
                        "Preparing page {page}… try dragging again in a moment.",
                        &[("page", (page_index + 1).to_string())],
                    ));
                }
                return;
            }
            state.preparing = Some(key.clone());
            state.failed = None;
        }
        if announce {
            controller.show_toast(&trf(
                "Preparing page {page}… try dragging again in a moment.",
                &[("page", (page_index + 1).to_string())],
            ));
        }
        let stem = path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_else(|| tr("document"));
        let file_name = trf(
            "{stem}-page-{from}.pdf",
            &[("stem", stem), ("from", (page_index + 1).to_string())],
        );
        let (sender, receiver) = std::sync::mpsc::channel::<
            Result<(crate::temp_file::PrivateTempDir, PathBuf), String>,
        >();
        let receiver_slot = Rc::new(RefCell::new(Some(receiver)));
        let slot = receiver_slot.clone();
        let drag = self.clone();
        let result_key = key.clone();
        let token = crate::ui_dispatch::register(Rc::new(move || {
            let result = slot.borrow().as_ref().map(|rx| rx.try_recv());
            match result {
                Some(Ok(Ok((dir, file)))) => {
                    let mut state = drag.state.borrow_mut();
                    if state.preparing.as_ref() == Some(&result_key) {
                        state.preparing = None;
                        state.ready = Some(Ready {
                            key: result_key.clone(),
                            _dir: dir,
                            file,
                        });
                    }
                    false
                }
                Some(Ok(Err(message))) => {
                    let mut state = drag.state.borrow_mut();
                    if state.preparing.as_ref() == Some(&result_key) {
                        state.preparing = None;
                        state.failed = Some((result_key.clone(), message));
                    }
                    false
                }
                Some(Err(std::sync::mpsc::TryRecvError::Disconnected)) => {
                    let mut state = drag.state.borrow_mut();
                    if state.preparing.as_ref() == Some(&result_key) {
                        state.preparing = None;
                    }
                    false
                }
                _ => true,
            }
        }));
        let wake = crate::ui_dispatch::wake_fn(token);
        let spawned = std::thread::Builder::new()
            .name("bigpdfview-thumbnail-drag".into())
            .spawn(move || {
                let result = extract_page(&path, page_index, &file_name);
                let _ = sender.send(result);
                wake();
            });
        if spawned.is_err() {
            crate::ui_dispatch::unregister(token);
            self.state.borrow_mut().preparing = None;
        }
    }
}

/// Uma página fiel (tamanho dela, 100%, permissão respeitada na
/// execução) para dentro da pasta temporária privada.
fn extract_page(
    source: &Path,
    page_index: i32,
    file_name: &str,
) -> Result<(crate::temp_file::PrivateTempDir, PathBuf), String> {
    let dir = crate::temp_file::PrivateTempDir::create("bigpdfview-page-")
        .map_err(|error| error.to_string())?;
    let file = dir.path().join(file_name);
    let page = (page_index + 1).max(1) as u32;
    let options = crate::export_ui::extract_options(page, page, true, false);
    let cancel = AtomicBool::new(false);
    crate::print_file::print_to_file(
        source,
        &file,
        &options,
        &cancel,
        Instant::now() + Duration::from_secs(120),
    )
    .map_err(|failure| failure.message)?;
    Ok((dir, file))
}

#[cfg(test)]
mod tests {
    use super::extract_page;

    #[test]
    fn extract_page_writes_one_faithful_page() {
        // Fixture real do repositório: extrai a página 2 e
        // confere que saiu um PDF de uma página só.
        let source =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/medium.pdf");
        let (_dir, file) = extract_page(&source, 1, "medium-page-2.pdf").expect("extract");
        assert_eq!(
            file.file_name().and_then(|name| name.to_str()),
            Some("medium-page-2.pdf")
        );
        let info = crate::printing::inspect_pdf(&file).expect("inspect");
        assert_eq!(info.page_count, 1);
    }
}
