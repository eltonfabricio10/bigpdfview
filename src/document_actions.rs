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
    pub renderer: Rc<crate::engine::PdfRenderer>,
    pub printer: Rc<crate::printing::PrintService>,
    pub app: adw::Application,
    pub window: adw::ApplicationWindow,
    pub tab_manager: Rc<RefCell<DocumentTabManager>>,
    pub title_label: gtk4::Label,
    pub print_button: gtk4::Button,
    pub toolbar_host: gtk4::Box,
    pub search_host: gtk4::Box,
    pub menu_bar: gtk4::Box,
    pub header: gtk4::HeaderBar,
    /// Shared fullscreen flag (B26): one Rc for the whole window.
    pub fullscreen_active: Rc<std::cell::Cell<bool>>,
    /// The window's sidebars (M3): presentation hides them.
    pub sidebar: Rc<RefCell<Option<gtk4::Box>>>,
    pub auxiliary_sidebar: Rc<RefCell<Option<gtk4::Box>>>,
    /// Whether each sidebar was visible before presentation (M3).
    pub presentation_sidebar_was_visible: Rc<std::cell::Cell<bool>>,
    pub presentation_aux_was_visible: Rc<std::cell::Cell<bool>>,
    /// Apresentação é estado da janela, compartilhado entre abas
    /// (A6): os widgets escondidos são os da janela, não os da aba.
    pub presentation_active: Rc<std::cell::Cell<bool>>,
    pub presentation_was_fullscreen: Rc<std::cell::Cell<bool>>,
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
            context
                .toast_overlay
                .add_toast(adw::Toast::new("O documento já está aberto."));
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
            "Não foi possível abrir o PDF",
            &errors.join("\n"),
        );
    }
    opened
}

pub(crate) fn open_document_in_new_tab(
    context: &OpenDocumentContext,
    path: PathBuf,
) -> Result<Rc<ViewerController>, String> {
    // B10: validate before creating the tab, so a bad file does not
    // leave an empty tab behind.
    crate::engine::validate_pdf_content(&path)?;
    let filename = path
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "Documento".to_string());
    let new_controller = create_document_controller(DocumentControllerParams {
        app: context.app.clone(),
        window: &context.window,
        renderer: context.renderer.clone(),
        printer: context.printer.clone(),
        tab_manager: context.tab_manager.clone(),
        // B6: the controller used to open the document once for
        // `initial_path` and again right below — two parses, two
        // recents entries, two renders of page 1.
        initial_path: None,
        title: context.title_label.clone(),
        print_button: context.print_button.clone(),
        toolbar_host: context.toolbar_host.clone(),
        search_host: context.search_host.clone(),
        menu_bar: context.menu_bar.clone(),
        header: context.header.clone(),
        fullscreen_active: context.fullscreen_active.clone(),
        sidebar: context.sidebar.clone(),
        auxiliary_sidebar: context.auxiliary_sidebar.clone(),
        presentation_sidebar_was_visible: context.presentation_sidebar_was_visible.clone(),
        presentation_aux_was_visible: context.presentation_aux_was_visible.clone(),
        presentation_active: context.presentation_active.clone(),
        presentation_was_fullscreen: context.presentation_was_fullscreen.clone(),
        toast_overlay: context.toast_overlay.clone(),
    });
    context.tab_manager.borrow().add_tab_with_path(
        &new_controller.root,
        &filename,
        Some(path.clone()),
    );
    context
        .tab_manager
        .borrow()
        .register_controller(&new_controller.root, new_controller.clone());
    // `open_document` records the recents entry and validates again
    // (the resume path calls it directly); here the validation above
    // already ran, so open the pre-validated document.
    new_controller.open_document_validated(path);
    Ok(new_controller)
}

pub(crate) fn show_open_dialog(
    context: OpenDocumentContext,
    // B4: `None` when no tab is open — the dialog itself is
    // window-level; only the status messages need a controller.
    controller: Option<Rc<ViewerController>>,
    last_directory: Option<PathBuf>,
) {
    let dialog = gtk4::FileDialog::builder().title("Abrir PDF").build();
    let filter = gtk4::FileFilter::new();
    filter.set_name(Some("Documentos PDF"));
    filter.add_mime_type("application/pdf");
    filter.add_pattern("*.pdf");
    let filters = gtk4::gio::ListStore::new::<gtk4::FileFilter>();
    filters.append(&filter);
    dialog.set_filters(Some(&filters));
    dialog.set_default_filter(Some(&filter));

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
                        .add_toast(adw::Toast::new("Nenhum arquivo PDF foi selecionado."));
                    return;
                }
                for path in &paths {
                    if let Some(parent) = path.parent() {
                        remember_last_directory(parent);
                    }
                }
                open_paths_with_feedback(&context, paths);
            }
            Err(error) if error.matches(gtk4::gio::IOErrorEnum::Cancelled) => {}
            Err(error) => {
                crate::dialogs::show_error_dialog(
                    &context.window,
                    "Abrir PDF",
                    &format!("Não foi possível abrir o seletor de arquivos: {error}"),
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
