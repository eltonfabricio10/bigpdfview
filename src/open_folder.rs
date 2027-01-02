//! Abrir uma pasta inteira: todos os PDF dela, cada um numa
//! aba, com a opção de incluir as subpastas (pedido do
//! usuário). Seletor de pasta do sistema, depois uma
//! confirmação simples com o checkbox "Incluir subpastas"
//! (a escolha fica lembrada). A varredura roda em segundo
//! plano; pasta com muitos PDF confirma antes de abrir tudo,
//! para um clique errado na pasta errada não virar centenas
//! de abas. Já aberto não duplica, a primeira da ordem
//! alfabética fica na frente e a sessão de abas grava uma
//! vez só no fim.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc;

use adw::prelude::*;
use gtk4::prelude::*;
use libadwaita as adw;

use crate::document_actions::{open_document_in_new_tab, OpenDocumentContext};
use crate::i18n::{ntr, tr, trf};

/// Acima disto, confirma antes de abrir: pasta de trabalho
/// comum passa longe; pasta errada (a casa inteira com
/// subpastas) para aqui e pergunta.
const CONFIRM_ABOVE: usize = 50;

pub(crate) struct FolderScan {
    pub(crate) pdfs: Vec<PathBuf>,
    /// Subpastas que não deu para ler (sem permissão etc.):
    /// avisadas em linguagem simples, nunca em silêncio.
    pub(crate) unreadable_dirs: usize,
}

fn is_pdf(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.as_encoded_bytes().eq_ignore_ascii_case(b"pdf"))
}

/// Chave de ordem natural: "cap2" antes de "cap10", sem
/// diferenciar maiúscula de minúscula.
fn natural_key(text: &str) -> Vec<(bool, u64, String)> {
    let mut key = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(first) = chars.next() {
        if first.is_ascii_digit() {
            let mut number = String::from(first);
            while chars.peek().is_some_and(|c| c.is_ascii_digit()) {
                number.push(chars.next().expect("peeked digit"));
            }
            key.push((true, number.parse().unwrap_or(u64::MAX), String::new()));
        } else {
            let mut word = String::from(first);
            while chars.peek().is_some_and(|c| !c.is_ascii_digit()) {
                word.push(chars.next().expect("peeked char"));
            }
            key.push((false, 0, word.to_lowercase()));
        }
    }
    key
}

/// Todos os PDF da pasta, em ordem natural pelo caminho
/// relativo. Com `recursive`, entra nas subpastas; atalho de
/// pasta (link simbólico) não é seguido, para não girar em
/// círculo nem sair da pasta escolhida sem a pessoa saber.
/// Arquivo PDF por atalho entra normalmente.
pub(crate) fn scan_folder_pdfs(folder: &Path, recursive: bool) -> FolderScan {
    let mut pdfs = Vec::new();
    let mut unreadable_dirs = 0;
    let mut pending = vec![folder.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(_) => {
                unreadable_dirs += 1;
                continue;
            }
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() {
                if recursive {
                    pending.push(path);
                }
            } else if is_pdf(&path) && path.is_file() {
                pdfs.push(path);
            }
        }
    }
    pdfs.sort_by(|a, b| {
        let relative = |path: &PathBuf| {
            path.strip_prefix(folder)
                .unwrap_or(path)
                .to_string_lossy()
                .into_owned()
        };
        natural_key(&relative(a)).cmp(&natural_key(&relative(b)))
    });
    FolderScan {
        pdfs,
        unreadable_dirs,
    }
}

/// Seletor de pasta do sistema + confirmação com checkbox.
/// `last_directory` é onde o seletor abre.
pub(crate) fn show_open_folder_dialog(
    context: OpenDocumentContext,
    last_directory: Option<PathBuf>,
) {
    let dialog = gtk4::FileDialog::builder()
        .title(tr("Open folder"))
        .accept_label(tr("Choose folder"))
        .build();
    let last_directory = crate::session::last_directory_for_home_path().or(last_directory);
    if let Some(directory) = last_directory {
        let folder = gtk4::gio::File::for_path(&directory);
        dialog.set_initial_folder(Some(&folder));
    }
    let parent = context.window.clone();
    dialog.select_folder(
        Some(&parent),
        None::<&gtk4::gio::Cancellable>,
        move |result| match result {
            Ok(folder) => {
                if let Some(path) = folder.path() {
                    confirm_open_folder(context.clone(), path);
                }
            }
            Err(error) if crate::dialogs::is_dialog_cancelled(&error) => {}
            Err(error) => {
                crate::dialogs::show_error_dialog(
                    &context.window,
                    &tr("Open folder"),
                    &trf(
                        "Could not open the folder picker: {error}",
                        &[("error", error.to_string())],
                    ),
                );
            }
        },
    );
}

/// Confirmação simples: qual pasta, checkbox de subpastas
/// (lembrado da última vez) e Abrir/Cancelar.
pub(crate) fn confirm_open_folder(context: OpenDocumentContext, folder: PathBuf) {
    let recursive_check = gtk4::CheckButton::with_label(&tr("Include subfolders"));
    recursive_check.set_active(crate::session::with_current_app_settings(|settings| {
        settings.open_folder_recursive
    }));
    recursive_check.set_halign(gtk4::Align::Center);
    let name = folder
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| folder.display().to_string());
    let dialog = adw::AlertDialog::builder()
        .heading(tr("Open folder"))
        .body(trf(
            "Open every PDF in “{folder}”, each in its own tab?",
            &[("folder", name)],
        ))
        .extra_child(&recursive_check)
        .build();
    dialog.add_response("cancel", &tr("Cancel"));
    dialog.add_response("open", &tr("Open PDFs"));
    dialog.set_response_appearance("open", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("open"));
    dialog.set_close_response("cancel");
    let context_for_response = context.clone();
    let folder_for_response = folder.clone();
    dialog.connect_response(None, move |_, response| {
        if response != "open" {
            return;
        }
        let recursive = recursive_check.is_active();
        // Lembra a escolha do checkbox para a próxima pasta.
        let mut settings = crate::session::current_app_settings();
        if settings.open_folder_recursive != recursive {
            settings.open_folder_recursive = recursive;
            let _ = crate::session::save_current_app_settings(&settings);
        }
        crate::session::remember_last_directory(&folder_for_response);
        scan_and_open(
            context_for_response.clone(),
            folder_for_response.clone(),
            recursive,
        );
    });
    dialog.present(Some(&context.window));
}

/// Varre em segundo plano (pasta de rede/subpastas pode
/// demorar) e abre na thread da interface quando voltar.
fn scan_and_open(context: OpenDocumentContext, folder: PathBuf, recursive: bool) {
    let (tx, rx) = mpsc::channel::<FolderScan>();
    let rx = Rc::new(RefCell::new(Some(rx)));
    let context_for_wake = context.clone();
    let folder_for_wake = folder.clone();
    let token = crate::ui_dispatch::register(Rc::new(move || {
        let result = rx.borrow_mut().as_ref().map(|rx| rx.try_recv());
        match result {
            Some(Ok(scan)) => {
                *rx.borrow_mut() = None;
                open_scanned(
                    context_for_wake.clone(),
                    folder_for_wake.clone(),
                    recursive,
                    scan,
                );
                false
            }
            Some(Err(mpsc::TryRecvError::Disconnected)) => {
                *rx.borrow_mut() = None;
                context_for_wake
                    .toast_overlay
                    .add_toast(adw::Toast::new(&tr(
                        "Could not read this folder. Try again in a moment.",
                    )));
                false
            }
            _ => true,
        }
    }));
    let folder_for_thread = folder.clone();
    let spawned = std::thread::Builder::new()
        .name("bigpdfview-open-folder".into())
        .spawn(move || {
            let scan = scan_folder_pdfs(&folder_for_thread, recursive);
            let _ = tx.send(scan);
            crate::ui_dispatch::wake(token);
        });
    if spawned.is_err() {
        context.toast_overlay.add_toast(adw::Toast::new(&tr(
            "Could not read this folder. Try again in a moment.",
        )));
    }
}

fn open_scanned(context: OpenDocumentContext, _folder: PathBuf, recursive: bool, scan: FolderScan) {
    if scan.pdfs.is_empty() {
        context
            .toast_overlay
            .add_toast(adw::Toast::new(&if recursive {
                tr("No PDF found in this folder or its subfolders.")
            } else {
                tr("No PDF found in this folder.")
            }));
        return;
    }
    if scan.pdfs.len() > CONFIRM_ABOVE {
        let count = scan.pdfs.len();
        let dialog = adw::AlertDialog::builder()
            .heading(tr("Open folder"))
            .body(ntr(
                "{count} PDF was found. Open it in a tab?",
                "{count} PDFs were found. Open all of them, each in its own tab?",
                count as u64,
                &[("count", count.to_string())],
            ))
            .build();
        dialog.add_response("cancel", &tr("Cancel"));
        dialog.add_response("open", &tr("Open all"));
        dialog.set_response_appearance("open", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");
        let context_for_response = context.clone();
        dialog.connect_response(None, move |_, response| {
            if response == "open" {
                open_all(
                    &context_for_response,
                    scan.pdfs.clone(),
                    scan.unreadable_dirs,
                );
            }
        });
        dialog.present(Some(&context.window));
        return;
    }
    open_all(&context, scan.pdfs, scan.unreadable_dirs);
}

/// Abre todos: já aberto não duplica, a sessão grava uma vez
/// só no fim e a primeira da ordem fica na frente.
fn open_all(context: &OpenDocumentContext, pdfs: Vec<PathBuf>, unreadable_dirs: usize) {
    let first = pdfs.first().cloned();
    let mut opened = 0usize;
    let mut already_open = 0usize;
    let mut errors = Vec::new();
    context
        .tab_manager
        .borrow()
        .set_tab_session_save_suppressed(true);
    for path in pdfs {
        if context.tab_manager.borrow().has_open_path(&path) {
            already_open += 1;
            continue;
        }
        match open_document_in_new_tab(context, path.clone()) {
            Ok(_) => opened += 1,
            Err(error) => errors.push(format!("{}: {error}", path.display())),
        }
    }
    if let Some(first) = &first {
        context.tab_manager.borrow().activate_path(first);
    }
    context
        .tab_manager
        .borrow()
        .set_tab_session_save_suppressed(false);
    context.tab_manager.borrow().save_tab_session_now();

    if !errors.is_empty() {
        crate::dialogs::show_error_dialog(
            &context.window,
            &tr("Could not open the PDF"),
            &errors.join("\n"),
        );
    }
    let mut message = if opened > 0 {
        ntr(
            "{count} PDF opened.",
            "{count} PDFs opened.",
            opened as u64,
            &[("count", opened.to_string())],
        )
    } else {
        tr("Every PDF in this folder is already open.")
    };
    if already_open > 0 && opened > 0 {
        message.push(' ');
        message.push_str(&ntr(
            "{count} was already open and was not duplicated.",
            "{count} were already open and were not duplicated.",
            already_open as u64,
            &[("count", already_open.to_string())],
        ));
    }
    if unreadable_dirs > 0 {
        message.push(' ');
        message.push_str(&ntr(
            "{count} subfolder could not be read and was skipped.",
            "{count} subfolders could not be read and were skipped.",
            unreadable_dirs as u64,
            &[("count", unreadable_dirs.to_string())],
        ));
    }
    context.toast_overlay.add_toast(adw::Toast::new(&message));
}

#[cfg(test)]
mod tests {
    use super::scan_folder_pdfs;
    use std::path::PathBuf;

    fn temp_folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "bigpdfview-open-folder-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp folder");
        dir
    }

    fn touch(path: &std::path::Path) {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("parent dir");
        std::fs::write(path, b"%PDF-").expect("touch");
    }

    #[test]
    fn scan_finds_only_pdfs_in_natural_order() {
        let folder = temp_folder("ordem");
        touch(&folder.join("cap10.pdf"));
        touch(&folder.join("cap2.PDF"));
        touch(&folder.join("cap1.pdf"));
        touch(&folder.join("notas.txt"));
        touch(&folder.join("sem-extensao"));
        let scan = scan_folder_pdfs(&folder, false);
        let names: Vec<String> = scan
            .pdfs
            .iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["cap1.pdf", "cap2.PDF", "cap10.pdf"]);
        assert_eq!(scan.unreadable_dirs, 0);
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn scan_recursive_enters_subfolders_only_when_asked() {
        let folder = temp_folder("recursivo");
        touch(&folder.join("raiz.pdf"));
        touch(&folder.join("sub").join("dentro.pdf"));
        touch(&folder.join("sub").join("fundo").join("fundo.pdf"));

        let flat = scan_folder_pdfs(&folder, false);
        assert_eq!(flat.pdfs.len(), 1);

        let deep = scan_folder_pdfs(&folder, true);
        let relatives: Vec<String> = deep
            .pdfs
            .iter()
            .map(|path| {
                path.strip_prefix(&folder)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert_eq!(
            relatives,
            ["raiz.pdf", "sub/dentro.pdf", "sub/fundo/fundo.pdf"]
        );
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[cfg(unix)]
    #[test]
    fn scan_does_not_follow_folder_links() {
        let folder = temp_folder("atalho");
        touch(&folder.join("raiz.pdf"));
        let outside = temp_folder("fora");
        touch(&outside.join("fora.pdf"));
        std::os::unix::fs::symlink(&outside, folder.join("atalho")).expect("symlink");
        let scan = scan_folder_pdfs(&folder, true);
        assert_eq!(scan.pdfs.len(), 1);
        let _ = std::fs::remove_dir_all(&folder);
        let _ = std::fs::remove_dir_all(&outside);
    }
}
