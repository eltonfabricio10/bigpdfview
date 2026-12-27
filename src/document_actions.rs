use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use gtk4::prelude::*;
use libadwaita as adw;

use crate::app::{create_document_controller, ViewerController};
use crate::document_tabs::DocumentTabManager;
use crate::session::remember_last_directory;
use crate::window::DocumentControllerParams;

pub(crate) fn selected_pdf_paths(model: &gtk4::gio::ListModel) -> Vec<PathBuf> {
    let mut selected = Vec::new();
    for index in 0..model.n_items() {
        let Some(item) = model.item(index) else {
            continue;
        };
        let Ok(file) = item.downcast::<gtk4::gio::File>() else {
            continue;
        };
        let Some(path) = file.path() else {
            continue;
        };
        // B44: compare the extension as bytes, not via `to_str()` —
        // a non-UTF-8 file name used to be silently dropped.
        if path
            .extension()
            .is_some_and(|extension| extension.as_encoded_bytes().eq_ignore_ascii_case(b"pdf"))
        {
            selected.push(path);
        }
    }
    selected
}

#[derive(Clone)]
pub(crate) struct OpenDocumentContext {
    /// Shared render/print services for the whole window: every tab
    /// registers as an owner; closing a tab never stops them.
    pub poppler: std::sync::Arc<crate::poppler_service::PopplerService>,
    pub printer: Rc<crate::printing::PrintService>,
    pub app: adw::Application,
    pub window: adw::ApplicationWindow,
    pub tab_manager: Rc<RefCell<DocumentTabManager>>,
    pub title_label: gtk4::Label,
    pub print_button: gtk4::Button,
    pub toolbar_host: gtk4::Box,
    pub search_host: gtk4::Box,
    /// Toasts da janela, compartilhados entre abas.
    pub toast_overlay: adw::ToastOverlay,
}

/// Separa os PDFs dos demais arquivos soltados na janela. Função
/// pura, testável sem simular o arrastar-e-soltar.
pub(crate) fn split_dropped_paths(paths: Vec<PathBuf>) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let mut pdfs = Vec::new();
    let mut rejected = Vec::new();
    for path in paths {
        if path
            .extension()
            .is_some_and(|extension| extension.as_encoded_bytes().eq_ignore_ascii_case(b"pdf"))
        {
            pdfs.push(path);
        } else {
            rejected.push(path);
        }
    }
    (pdfs, rejected)
}

/// Abre vários PDFs (arrastar-e-soltar, recentes, seletor) e mostra
/// um único diálogo com os que falharam, em português. Devolve
/// quantos abriram.
pub(crate) fn open_paths_with_feedback(
    context: &OpenDocumentContext,
    paths: Vec<PathBuf>,
) -> usize {
    let mut opened = 0;
    let mut errors = Vec::new();
    for path in paths {
        if context.tab_manager.borrow().has_open_path(&path) {
            context.tab_manager.borrow().activate_path(&path);
            context
                .toast_overlay
                .add_toast(adw::Toast::new(&crate::i18n::tr(
                    "The document is already open; showing its tab.",
                )));
            continue;
        }
        match open_document_in_new_tab(context, path.clone()) {
            Ok(_) => opened += 1,
            Err(error) => errors.push(format!("{}: {error}", path.display())),
        }
    }
    if !errors.is_empty() {
        crate::dialogs::show_error_dialog(
            &context.window,
            &crate::i18n::tr("Could not open the PDF"),
            &errors.join("\n"),
        );
    }
    opened
}

pub(crate) fn open_document_in_new_tab(
    context: &OpenDocumentContext,
    path: PathBuf,
) -> Result<Rc<ViewerController>, String> {
    open_document_in_new_tab_with(context, path, false)
}

/// Aba restaurada da sessão: erro de abertura vira toast e a aba
/// é pulada, sem modal bloqueando a abertura do programa.
pub(crate) fn open_document_in_new_tab_restoring(
    context: &OpenDocumentContext,
    path: PathBuf,
) -> Result<Rc<ViewerController>, String> {
    open_document_in_new_tab_with(context, path, true)
}

/// Guia vazia pelo botão +: tela inicial (recentes e Abrir) numa
/// aba própria, igual navegador. Não entra na sessão como
/// documento; abrir um PDF nela preenche a mesma guia.
pub(crate) fn open_empty_tab(context: &OpenDocumentContext, last_directory: Option<PathBuf>) {
    let controller = create_document_controller(DocumentControllerParams {
        app: context.app.clone(),
        window: &context.window,
        poppler: context.poppler.clone(),
        printer: context.printer.clone(),
        tab_manager: context.tab_manager.clone(),
        initial_path: None,
        title: context.title_label.clone(),
        print_button: context.print_button.clone(),
        toolbar_host: context.toolbar_host.clone(),
        search_host: context.search_host.clone(),
        toast_overlay: context.toast_overlay.clone(),
    });
    let empty_slot: Rc<RefCell<Option<Rc<crate::empty_state::EmptyState>>>> =
        Rc::new(RefCell::new(None));
    let clear_slot = empty_slot.clone();
    let open_context = context.clone();
    let open_controller = controller.clone();
    let recent_context = context.clone();
    let clear_window = context.window.clone();
    let clear_toast_overlay = context.toast_overlay.clone();
    let empty_state = Rc::new(crate::empty_state::EmptyState::new(
        Rc::new(move || {
            show_open_dialog(
                open_context.clone(),
                Some(open_controller.clone()),
                last_directory.clone(),
            );
        }),
        Rc::new(move |path| {
            open_paths_with_feedback(&recent_context, vec![path]);
        }),
        Rc::new(move || {
            let slot = clear_slot.clone();
            crate::recent_documents::confirm_clear_recent_documents(
                &clear_window,
                &clear_toast_overlay,
                Rc::new(move || {
                    if let Some(state) = slot.borrow().clone() {
                        state.refresh();
                    }
                }),
            );
        }),
    ));
    *empty_slot.borrow_mut() = Some(empty_state.clone());
    // A tela inicial nasce com a aba: entrar depois, com a página
    // já visível, deixava a área em branco até trocar de aba.
    controller.attach_empty_tab_state(empty_state);
    context.tab_manager.borrow().add_tab_with_path(
        &controller.widgets.root,
        &crate::i18n::tr("New tab"),
        None,
    );
    context
        .tab_manager
        .borrow()
        .register_controller(&controller.widgets.root, controller.clone());
    controller.show_empty_tab_state();
}

fn open_document_in_new_tab_with(
    context: &OpenDocumentContext,
    path: PathBuf,
    restoring: bool,
) -> Result<Rc<ViewerController>, String> {
    // Guia vazia ativa: o PDF preenche ela, na mesma posição,
    // em vez de nascer outra aba ao lado (igual navegador).
    if !restoring {
        if let Some(controller) = crate::window::active_controller(&context.tab_manager)
            .filter(|controller| controller.is_empty_tab())
        {
            let filename = path
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_else(|| crate::i18n::tr("Document"));
            context.tab_manager.borrow().set_tab_document(
                &controller.widgets.root,
                &filename,
                Some(path.clone()),
            );
            crate::open_flow::begin_open(&controller, path, false);
            return Ok(controller);
        }
    }
    // A aba nasce em estado "abrindo…" e a validação roda no
    // serviço, sem congelar a janela: senha pede no diálogo
    // próprio, erro claro fecha a aba que nasceu para ele (sem aba
    // fantasma), e cancelar funciona durante a espera. Nada é
    // lembrado (recentes/último) antes de abrir de verdade.
    let filename = path
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| crate::i18n::tr("Document"));
    let new_controller = create_document_controller(DocumentControllerParams {
        app: context.app.clone(),
        window: &context.window,
        poppler: context.poppler.clone(),
        printer: context.printer.clone(),
        tab_manager: context.tab_manager.clone(),
        initial_path: None,
        title: context.title_label.clone(),
        print_button: context.print_button.clone(),
        toolbar_host: context.toolbar_host.clone(),
        search_host: context.search_host.clone(),
        toast_overlay: context.toast_overlay.clone(),
    });
    context.tab_manager.borrow().add_tab_with_path(
        &new_controller.widgets.root,
        &filename,
        Some(path.clone()),
    );
    context
        .tab_manager
        .borrow()
        .register_controller(&new_controller.widgets.root, new_controller.clone());
    if restoring {
        crate::open_flow::begin_open_restoring(&new_controller, path);
    } else {
        crate::open_flow::begin_open(&new_controller, path, true);
    }
    Ok(new_controller)
}

pub(crate) fn show_open_dialog(
    context: OpenDocumentContext,
    // B4: `None` when no tab is open — the dialog itself is
    // window-level; only the status messages need a controller.
    controller: Option<Rc<ViewerController>>,
    last_directory: Option<PathBuf>,
) {
    let dialog = gtk4::FileDialog::builder()
        .title(crate::i18n::tr("Open PDF"))
        .accept_label(crate::i18n::tr("Open"))
        .build();
    let filter = gtk4::FileFilter::new();
    filter.set_name(Some(&crate::i18n::tr("PDF documents")));
    filter.add_mime_type("application/pdf");
    filter.add_pattern("*.pdf");
    let filters = gtk4::gio::ListStore::new::<gtk4::FileFilter>();
    filters.append(&filter);
    dialog.set_filters(Some(&filters));
    dialog.set_default_filter(Some(&filter));

    // A última pasta é relida a cada abertura do seletor: a
    // capturada no início da sessão fazia o Ctrl+O voltar sempre
    // para a pasta antiga depois de abrir de outra.
    let last_directory = crate::session::last_directory_for_home_path().or(last_directory);
    if let Some(directory) = last_directory {
        let folder = gtk4::gio::File::for_path(&directory);
        dialog.set_initial_folder(Some(&folder));
    }

    let dialog_parent = context.window.clone();
    let _ = controller;
    dialog.open_multiple(
        Some(&dialog_parent),
        None::<&gtk4::gio::Cancellable>,
        move |result| match result {
            Ok(files) => {
                let paths = selected_pdf_paths(&files);
                if paths.is_empty() {
                    context
                        .toast_overlay
                        .add_toast(adw::Toast::new(&crate::i18n::tr(
                            "No PDF file was selected.",
                        )));
                    return;
                }
                for path in &paths {
                    if let Some(parent) = path.parent() {
                        remember_last_directory(parent);
                    }
                }
                open_paths_with_feedback(&context, paths);
            }
            Err(error) if crate::dialogs::is_dialog_cancelled(&error) => {}
            Err(error) => {
                crate::dialogs::show_error_dialog(
                    &context.window,
                    &crate::i18n::tr("Open PDF"),
                    &crate::i18n::trf(
                        "Could not open the file picker: {error}",
                        &[("error", error.to_string())],
                    ),
                );
            }
        },
    );
}

#[cfg(test)]
mod tests {
    use super::split_dropped_paths;
    use std::path::PathBuf;

    #[test]
    fn dropped_paths_keep_only_pdfs() {
        let (pdfs, rejected) = split_dropped_paths(vec![
            PathBuf::from("/tmp/a.pdf"),
            PathBuf::from("/tmp/b.txt"),
            PathBuf::from("/tmp/C.PDF"),
            PathBuf::from("/tmp/sem-extensao"),
        ]);
        assert_eq!(
            pdfs,
            vec![PathBuf::from("/tmp/a.pdf"), PathBuf::from("/tmp/C.PDF")]
        );
        assert_eq!(rejected.len(), 2);
    }
}
