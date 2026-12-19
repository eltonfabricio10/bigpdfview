//! Exportações do uso diário: extrair páginas como PDF novo
//! (pelo caminho fiel de salvar, `print_file`) e salvar a página
//! atual como imagem PNG. Nunca sobrescreve em silêncio, nunca
//! toca o original, erro sempre em português claro.

use crate::app::ViewerController;
use crate::printing::{PrintErrorKind, PrintOptions, PrintOrientation, PrintScale};
use gtk4 as gtk;
use gtk4::prelude::*;
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

fn current_document(controller: &ViewerController) -> Option<(PathBuf, i32, i32)> {
    let state = controller.runtime.state.borrow();
    state
        .path
        .clone()
        .map(|path| (path, state.page_index, state.page_count))
}

fn dialog_window(controller: &ViewerController, title: &str) -> (gtk::Window, gtk::Box) {
    let dialog = gtk::Window::new();
    dialog.set_transient_for(Some(&controller.chrome.window));
    dialog.set_modal(true);
    dialog.set_title(Some(title));
    dialog.set_default_size(360, -1);
    crate::dialogs::close_on_escape(&dialog);
    let root = gtk::Box::new(gtk::Orientation::Vertical, 12);
    root.set_margin_top(16);
    root.set_margin_bottom(16);
    root.set_margin_start(16);
    root.set_margin_end(16);
    dialog.set_child(Some(&root));
    (dialog, root)
}

fn label(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_xalign(0.0);
    label.set_wrap(true);
    label
}

/// Extrair páginas: intervalo escolhido vira PDF novo no mesmo
/// tamanho de página, pelo caminho fiel de salvar. Permissão de
/// cópia conferida antes: PDF que proíbe cópia não é extraído
/// (respeitar sempre), com aviso claro em vez do diálogo.
pub(crate) fn show_extract_dialog(controller: &Rc<ViewerController>) {
    let Some((path, page_index, _)) = current_document(controller) else {
        controller.show_toast("Abra um PDF antes de extrair páginas.");
        return;
    };
    crate::page_interaction::with_copy_permission(controller, path, page_index, |controller| {
        show_extract_dialog_allowed(controller);
    });
}

fn show_extract_dialog_allowed(controller: &Rc<ViewerController>) {
    let Some((path, page_index, page_count)) = current_document(controller) else {
        controller.show_toast("Abra um PDF antes de extrair páginas.");
        return;
    };
    if page_count <= 0 {
        controller.show_toast("O documento ainda está carregando. Tente de novo em seguida.");
        return;
    }
    let (dialog, root) = dialog_window(controller, "Extrair páginas");
    root.append(&label(&format!(
        "Salvar um intervalo de páginas como um PDF novo (documento com {page_count} páginas). O original não é alterado."
    )));
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let from_spin = gtk::SpinButton::with_range(1.0, f64::from(page_count), 1.0);
    from_spin.set_value(f64::from(page_index + 1));
    let to_spin = gtk::SpinButton::with_range(1.0, f64::from(page_count), 1.0);
    to_spin.set_value(f64::from(page_index + 1));
    row.append(&label("Da página"));
    row.append(&from_spin);
    row.append(&label("até"));
    row.append(&to_spin);
    root.append(&row);
    let range_error = label("");
    range_error.add_css_class("error");
    range_error.set_visible(false);
    root.append(&range_error);
    // Aviso de desproteção, preenchido em segundo plano pela
    // inspeção: extrair gera arquivo novo, sem a senha do original
    // — a pessoa tem de saber antes, não depois.
    let encrypted_note = label("");
    encrypted_note.set_visible(false);
    root.append(&encrypted_note);
    let document_encrypted = Rc::new(Cell::new(false));
    {
        let (sender, receiver) = std::sync::mpsc::channel::<bool>();
        let receiver = Rc::new(RefCell::new(Some(receiver)));
        let slot = receiver.clone();
        let note = encrypted_note.clone();
        let flag = document_encrypted.clone();
        let dialog_weak = dialog.downgrade();
        let token = crate::ui_dispatch::register(Rc::new(move || {
            if dialog_weak.upgrade().is_none() {
                return false;
            }
            let result = slot.borrow().as_ref().map(|rx| rx.try_recv());
            match result {
                Some(Ok(encrypted)) => {
                    flag.set(encrypted);
                    if encrypted {
                        note.set_text(
                            "Atenção: este documento está protegido por senha. \
                             O PDF extraído NÃO terá essa proteção: quem receber \
                             o arquivo novo abre sem senha.",
                        );
                        note.set_visible(true);
                    }
                    false
                }
                Some(Err(std::sync::mpsc::TryRecvError::Disconnected)) => false,
                _ => true,
            }
        }));
        let wake = crate::ui_dispatch::wake_fn(token);
        let path_for_inspect = path.clone();
        let spawned = std::thread::Builder::new()
            .name("bigpdfview-extract-inspect".into())
            .spawn(move || {
                let encrypted = crate::printing::inspect_pdf(&path_for_inspect)
                    .map(|info| info.encrypted)
                    .unwrap_or(false);
                let _ = sender.send(encrypted);
                wake();
            });
        if spawned.is_err() {
            crate::ui_dispatch::unregister(token);
            encrypted_note.set_text(
                "Não foi possível conferir se este documento está protegido por senha. \
                 Se ele estiver, o PDF extraído não terá essa proteção.",
            );
            encrypted_note.set_visible(true);
        }
    }
    let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    actions.set_halign(gtk::Align::End);
    let cancel = gtk::Button::with_label("Cancelar");
    let extract = gtk::Button::with_label("Escolher arquivo e extrair");
    extract.add_css_class("suggested-action");
    actions.append(&cancel);
    actions.append(&extract);
    root.append(&actions);

    let dialog_cancel = dialog.clone();
    cancel.connect_clicked(move |_| dialog_cancel.close());
    let weak = Rc::downgrade(controller);
    let dialog_extract = dialog.clone();
    let range_error_click = range_error.clone();
    let from_spin_click = from_spin.clone();
    let to_spin_click = to_spin.clone();
    extract.connect_clicked(move |_| {
        let from_raw = from_spin_click.value_as_int().max(1);
        let to_raw = to_spin_click.value_as_int().max(1);
        let (from, to, swapped) = normalize_page_range(from_raw, to_raw);
        if swapped {
            // Intervalo invertido nunca vira uma página só em
            // silêncio: troca os valores, avisa e espera conferir.
            from_spin_click.set_value(f64::from(from));
            to_spin_click.set_value(f64::from(to));
            range_error_click.set_text(&format!(
                "A página final era menor que a inicial. Troquei para da {from} até {to}; confira e clique de novo."
            ));
            range_error_click.set_visible(true);
            return;
        }
        range_error_click.set_visible(false);
        let encrypted = document_encrypted.get();
        dialog_extract.close();
        if let Some(controller) = weak.upgrade() {
            choose_extract_destination(
                &controller,
                path.clone(),
                from as u32,
                to as u32,
                encrypted,
            );
        }
    });
    for spin in [&from_spin, &to_spin] {
        crate::dialogs::activate_on_enter(spin, &extract);
    }
    dialog.present();
}

/// Intervalo de páginas válido: devolve (início, fim, trocou?).
fn normalize_page_range(from: i32, to: i32) -> (i32, i32, bool) {
    if to < from {
        (to, from, true)
    } else {
        (from, to, false)
    }
}

fn choose_extract_destination(
    controller: &Rc<ViewerController>,
    source: PathBuf,
    from: u32,
    to: u32,
    encrypted: bool,
) {
    let stem = source
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| "documento".to_string());
    let suggested = if from == to {
        format!("{stem}-pagina-{from}.pdf")
    } else {
        format!("{stem}-paginas-{from}-{to}.pdf")
    };
    let dialog = gtk::FileDialog::builder()
        .title("Salvar páginas extraídas como PDF")
        .initial_name(&suggested)
        .build();
    if let Some(parent) = source.parent() {
        dialog.set_initial_folder(Some(&gtk::gio::File::for_path(parent)));
    }
    let weak = Rc::downgrade(controller);
    dialog.save(
        Some(&controller.chrome.window),
        None::<&gtk::gio::Cancellable>,
        move |result| {
            let Some(controller) = weak.upgrade() else {
                return;
            };
            match result {
                Ok(file) => {
                    if let Some(destination) = file.path() {
                        // O seletor de arquivos já perguntou antes de
                        // substituir um arquivo existente; a recusa
                        // de sobrescrever do caminho de salvar fica
                        // como rede de segurança (corrida entre o
                        // seletor e a gravação).
                        run_extract(
                            &controller,
                            source.clone(),
                            destination,
                            from,
                            to,
                            true,
                            encrypted,
                        );
                    }
                }
                Err(error) if error.matches(gtk::gio::IOErrorEnum::Cancelled) => {}
                Err(error) => controller.show_error_dialog(
                    "Extrair páginas",
                    &format!("Não foi possível abrir o seletor de arquivos: {error}"),
                ),
            }
        },
    );
}

/// Opções fiéis ao tamanho de cada página: modo preservar
/// tamanhos (cada página na sua folha, inclusive deitada — papel
/// e orientação não mandam), 100%. Documento com tamanhos mistos
/// não sai cortado/em branco na folha da primeira página.
fn extract_options(from: u32, to: u32, overwrite: bool, encrypted: bool) -> PrintOptions {
    PrintOptions {
        page_range: Some((from, to)),
        orientation: PrintOrientation::Auto,
        scale: PrintScale::ActualSize,
        preserve_page_sizes: true,
        // Rede de segurança na execução: mesmo se o arquivo for
        // trocado entre o diálogo e a gravação, cópia proibida
        // não sai extraída.
        respect_copy_permission: true,
        document_encrypted: encrypted,
        overwrite_existing: overwrite,
        ..PrintOptions::default()
    }
}

fn run_extract(
    controller: &Rc<ViewerController>,
    source: PathBuf,
    destination: PathBuf,
    from: u32,
    to: u32,
    overwrite: bool,
    encrypted: bool,
) {
    let options = extract_options(from, to, overwrite, encrypted);
    controller.show_status("Extraindo páginas…");
    let (sender, receiver) =
        std::sync::mpsc::channel::<Result<String, crate::printing::PrintFailure>>();
    let receiver_slot = Rc::new(RefCell::new(Some(receiver)));
    let slot = receiver_slot.clone();
    let weak = Rc::downgrade(controller);
    let retry_source = source.clone();
    let retry_destination = destination.clone();
    let token = crate::ui_dispatch::register(Rc::new(move || {
        let result = slot.borrow().as_ref().map(|rx| rx.try_recv());
        match result {
            Some(Ok(Ok(message))) => {
                if let Some(controller) = weak.upgrade() {
                    controller.show_status(&message);
                    controller.show_toast("Páginas extraídas para o PDF novo.");
                }
                false
            }
            Some(Ok(Err(failure))) if failure.kind == PrintErrorKind::DestinationExists => {
                if let Some(controller) = weak.upgrade() {
                    let retry_source = retry_source.clone();
                    let retry_destination2 = retry_destination.clone();
                    confirm_overwrite(
                        &controller,
                        &retry_destination,
                        Box::new(move |controller| {
                            run_extract(
                                controller,
                                retry_source.clone(),
                                retry_destination2.clone(),
                                from,
                                to,
                                true,
                                encrypted,
                            );
                        }),
                    );
                }
                false
            }
            Some(Ok(Err(failure))) => {
                if let Some(controller) = weak.upgrade() {
                    controller
                        .show_error_dialog("Não foi possível extrair as páginas", &failure.message);
                    controller.show_status("A extração de páginas não foi concluída.");
                }
                false
            }
            Some(Err(std::sync::mpsc::TryRecvError::Disconnected)) => {
                if let Some(controller) = weak.upgrade() {
                    controller.show_error_dialog(
                        "Não foi possível extrair as páginas",
                        "A extração foi interrompida antes de terminar. Tente de novo.",
                    );
                    controller.show_status("A extração de páginas não foi concluída.");
                }
                false
            }
            _ => true,
        }
    }));
    let wake = crate::ui_dispatch::wake_fn(token);
    // Fora da thread da interface: compor as folhas passa pelo
    // serviço Poppler e pode demorar em documento grande.
    let spawned = std::thread::Builder::new()
        .name("bigpdfview-extract".into())
        .spawn(move || {
            let cancel = AtomicBool::new(false);
            let result = crate::print_file::print_to_file(
                &source,
                &destination,
                &options,
                &cancel,
                Instant::now() + Duration::from_secs(600),
            )
            .map(|outcome| outcome.message);
            let _ = sender.send(result);
            wake();
        });
    if spawned.is_err() {
        // Thread que não nasce não deixa "Extraindo páginas…"
        // eterno: erro visível em português.
        crate::ui_dispatch::unregister(token);
        controller.show_error_dialog(
            "Não foi possível extrair as páginas",
            "Não foi possível iniciar a extração neste computador. \
             Feche programas pesados e tente de novo.",
        );
        controller.show_status("A extração de páginas não foi concluída.");
    }
}

/// Página atual como imagem PNG, com escolha simples de tamanho.
/// Permissão de cópia conferida antes: PDF que proíbe cópia não
/// sai como imagem (respeitar sempre), com aviso claro.
pub(crate) fn show_page_image_dialog(controller: &Rc<ViewerController>) {
    let Some((path, page_index, _)) = current_document(controller) else {
        controller.show_toast("Abra um PDF antes de salvar a página como imagem.");
        return;
    };
    crate::page_interaction::with_copy_permission(controller, path, page_index, |controller| {
        show_page_image_dialog_allowed(controller);
    });
}

fn show_page_image_dialog_allowed(controller: &Rc<ViewerController>) {
    let Some((path, page_index, _)) = current_document(controller) else {
        controller.show_toast("Abra um PDF antes de salvar a página como imagem.");
        return;
    };
    let (dialog, root) = dialog_window(controller, "Salvar página como imagem");
    root.append(&label(&format!(
        "Salvar a página {} como imagem PNG. O PDF original não é alterado.",
        page_index + 1
    )));
    let sizes = gtk::DropDown::from_strings(&[
        "Tamanho normal (150 dpi) — para compartilhar",
        "Tamanho grande (300 dpi) — para imprimir/OCR",
        "Tamanho pequeno (96 dpi) — arquivo leve",
    ]);
    root.append(&sizes);
    let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    actions.set_halign(gtk::Align::End);
    let cancel = gtk::Button::with_label("Cancelar");
    let save = gtk::Button::with_label("Escolher arquivo e salvar");
    save.add_css_class("suggested-action");
    actions.append(&cancel);
    actions.append(&save);
    root.append(&actions);

    let dialog_cancel = dialog.clone();
    cancel.connect_clicked(move |_| dialog_cancel.close());
    dialog.set_default_widget(Some(&save));
    let weak = Rc::downgrade(controller);
    let dialog_save = dialog.clone();
    save.connect_clicked(move |_| {
        let dpi = match sizes.selected() {
            1 => 300.0,
            2 => 96.0,
            _ => 150.0,
        };
        dialog_save.close();
        if let Some(controller) = weak.upgrade() {
            choose_image_destination(&controller, path.clone(), page_index, dpi);
        }
    });
    dialog.present();
}

fn choose_image_destination(
    controller: &Rc<ViewerController>,
    source: PathBuf,
    page_index: i32,
    dpi: f64,
) {
    let stem = source
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| "documento".to_string());
    let suggested = format!("{stem}-pagina-{}.png", page_index + 1);
    let dialog = gtk::FileDialog::builder()
        .title("Salvar página como imagem PNG")
        .initial_name(&suggested)
        .build();
    if let Some(parent) = source.parent() {
        dialog.set_initial_folder(Some(&gtk::gio::File::for_path(parent)));
    }
    let weak = Rc::downgrade(controller);
    dialog.save(
        Some(&controller.chrome.window),
        None::<&gtk::gio::Cancellable>,
        move |result| {
            let Some(controller) = weak.upgrade() else {
                return;
            };
            match result {
                Ok(file) => {
                    if let Some(destination) = file.path() {
                        run_page_image(
                            &controller,
                            source.clone(),
                            destination,
                            page_index,
                            dpi,
                            false,
                        );
                    }
                }
                Err(error) if error.matches(gtk::gio::IOErrorEnum::Cancelled) => {}
                Err(error) => controller.show_error_dialog(
                    "Salvar página como imagem",
                    &format!("Não foi possível abrir o seletor de arquivos: {error}"),
                ),
            }
        },
    );
}

fn run_page_image(
    controller: &Rc<ViewerController>,
    source: PathBuf,
    destination: PathBuf,
    page_index: i32,
    dpi: f64,
    overwrite: bool,
) {
    if crate::print_file::is_same_file(&source, &destination) {
        controller.show_error_dialog(
            "Salvar página como imagem",
            "O arquivo de destino é o próprio documento. Escolha outro nome para não perder o original.",
        );
        return;
    }
    if destination.exists() && !overwrite {
        let retry_source = source.clone();
        let retry_destination = destination.clone();
        confirm_overwrite(
            controller,
            &destination,
            Box::new(move |controller| {
                run_page_image(
                    controller,
                    retry_source.clone(),
                    retry_destination.clone(),
                    page_index,
                    dpi,
                    true,
                );
            }),
        );
        return;
    }
    let rotation = controller.runtime.state.borrow().rotation;
    controller.show_status("Gerando a imagem da página…");
    let receiver_slot: crate::ui_dispatch::ReplyReceiver<crate::engine::ThumbnailImage> =
        Rc::new(RefCell::new(None));
    let slot = receiver_slot.clone();
    let weak = Rc::downgrade(controller);
    let token = crate::ui_dispatch::register(Rc::new(move || {
        let result = slot.borrow().as_ref().map(|rx| rx.try_recv());
        match result {
            Some(Ok(Ok(image))) => {
                if let Some(controller) = weak.upgrade() {
                    let (image_width, image_height) = (image.width, image.height);
                    match crate::ocr::encode_png(image)
                        .and_then(|png| write_atomic(&destination, &png))
                    {
                        Ok(()) => {
                            controller.show_status(&format!(
                                "Imagem salva ({} × {} pixels): {}",
                                image_width,
                                image_height,
                                destination.display()
                            ));
                            controller.show_toast("Imagem da página salva.");
                        }
                        Err(error) => {
                            controller.show_error_dialog("Não foi possível salvar a imagem", &error)
                        }
                    }
                }
                false
            }
            Some(Ok(Err(error))) => {
                if let Some(controller) = weak.upgrade() {
                    controller.show_error_dialog(
                        "Não foi possível salvar a imagem",
                        &format!("Não foi possível gerar a imagem da página: {error}"),
                    );
                }
                false
            }
            Some(Err(std::sync::mpsc::TryRecvError::Disconnected)) => {
                if let Some(controller) = weak.upgrade() {
                    controller.show_error_dialog(
                        "Não foi possível salvar a imagem",
                        "A geração da imagem foi interrompida antes de terminar. Tente de novo.",
                    );
                    controller.show_status("A imagem da página não foi salva.");
                }
                false
            }
            _ => true,
        }
    }));
    let rx = controller.services.poppler.page_image(
        controller.runtime.id,
        source,
        page_index,
        dpi / 72.0,
        rotation,
        crate::ui_dispatch::wake_fn(token),
    );
    *receiver_slot.borrow_mut() = Some(rx);
}

type OverwriteAction = Box<dyn Fn(&Rc<ViewerController>)>;

/// Pergunta antes de sobrescrever — nunca em silêncio.
fn confirm_overwrite(
    controller: &Rc<ViewerController>,
    destination: &Path,
    on_confirm: OverwriteAction,
) {
    use libadwaita::prelude::*;
    let dialog = libadwaita::AlertDialog::builder()
        .heading("Substituir o arquivo existente?")
        .body(format!(
            "Já existe um arquivo com esse nome:\n\n{}\n\nSubstituir o arquivo atual pelo novo?",
            destination.display()
        ))
        .build();
    dialog.add_response("cancel", "Cancelar");
    dialog.add_response("replace", "Substituir arquivo");
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    let weak = Rc::downgrade(controller);
    let on_confirm = RefCell::new(Some(on_confirm));
    dialog.connect_response(None, move |_, response| {
        if response == "replace" {
            if let (Some(controller), Some(action)) =
                (weak.upgrade(), on_confirm.borrow_mut().take())
            {
                action(&controller);
            }
        }
    });
    dialog.present(Some(&controller.chrome.window));
}

/// Escrita atômica: temporário privado no mesmo diretório (nome
/// imprevisível, criação exclusiva — link plantado não é seguido,
/// duas exportações não colidem), renomeia no fim. Falhar no meio
/// não deixa PNG parcial com nome bom.
fn write_atomic(destination: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    let parent = destination
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    if !parent.is_dir() {
        return Err(format!(
            "A pasta de destino não existe: {}.",
            parent.display()
        ));
    }
    let name = destination
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "pagina.png".to_string());
    let (temp, mut file) =
        crate::temp_file::create_private_temp(&parent, &format!(".{name}.bigpdfview-tmp-"), "")
            .map_err(|error| {
                format!("Não foi possível gravar a imagem na pasta de destino: {error}")
            })?;
    let write_result = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    if let Err(error) = write_result {
        let _ = std::fs::remove_file(&temp);
        return Err(format!(
            "Não foi possível gravar a imagem na pasta de destino: {error}"
        ));
    }
    // O temporário nasce 0600; o arquivo final fica com a
    // permissão do arquivo substituído, ou leitura normal.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::symlink_metadata(destination)
            .ok()
            .filter(|metadata| metadata.file_type().is_file())
            .map(|metadata| metadata.permissions().mode())
            .unwrap_or(0o644);
        let _ = std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(mode));
    }
    std::fs::rename(&temp, destination).map_err(|error| {
        let _ = std::fs::remove_file(&temp);
        format!("Não foi possível concluir a gravação da imagem: {error}")
    })
}

#[cfg(test)]
mod tests {
    use super::{normalize_page_range, write_atomic};

    #[test]
    fn inverted_extract_range_is_swapped_and_flagged() {
        assert_eq!(normalize_page_range(5, 3), (3, 5, true));
        assert_eq!(normalize_page_range(3, 5), (3, 5, false));
        assert_eq!(normalize_page_range(4, 4), (4, 4, false));
    }

    #[test]
    fn atomic_write_creates_and_replaces_without_leftovers() {
        let dir = std::env::temp_dir().join(format!("bigpdfview-export-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let destination = dir.join("pagina.png");
        write_atomic(&destination, b"primeiro").unwrap();
        assert_eq!(std::fs::read(&destination).unwrap(), b"primeiro");
        write_atomic(&destination, b"segundo").unwrap();
        assert_eq!(std::fs::read(&destination).unwrap(), b"segundo");
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_name().to_string_lossy().contains("tmp"))
            .collect();
        assert!(leftovers.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
