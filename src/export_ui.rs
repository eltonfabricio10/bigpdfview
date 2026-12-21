//! Exportações do uso diário: extrair páginas como PDF novo
//! (pelo caminho fiel de salvar, `print_file`) e salvar a página
//! atual como imagem PNG. Nunca sobrescreve em silêncio, nunca
//! toca o original, erro sempre em português claro.

use crate::app::ViewerController;
use crate::i18n::{ntr, tr, trf};
use crate::printing::{PrintErrorKind, PrintOptions, PrintOrientation, PrintScale};
use gtk4 as gtk;
use gtk4::prelude::*;
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

/// Índice do tamanho padrão na lista crescente
/// pequeno (96) → normal (150) → grande (300).
const DEFAULT_IMAGE_SIZE_INDEX: u32 = 1;

fn image_dpi_for_size_index(index: u32) -> f64 {
    match index {
        0 => 96.0,
        2 => 300.0,
        _ => 150.0,
    }
}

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
        controller.show_toast(&tr("Open a PDF before extracting pages."));
        return;
    };
    crate::page_interaction::with_copy_permission(controller, path, page_index, |controller| {
        show_extract_dialog_allowed(controller);
    });
}

fn show_extract_dialog_allowed(controller: &Rc<ViewerController>) {
    let Some((path, page_index, page_count)) = current_document(controller) else {
        controller.show_toast(&tr("Open a PDF before extracting pages."));
        return;
    };
    if page_count <= 0 {
        controller.show_toast(&tr("The document is still loading. Try again in a moment."));
        return;
    }
    let (dialog, root) = dialog_window(controller, &tr("Extract pages"));
    root.append(&label(&ntr(
        "Save a range of pages as a new PDF (document with {count} page). The original is not changed.",
        "Save a range of pages as a new PDF (document with {count} pages). The original is not changed.",
        page_count as u64,
        &[("count", page_count.to_string())],
    )));
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let from_spin = gtk::SpinButton::with_range(1.0, f64::from(page_count), 1.0);
    from_spin.set_value(f64::from(page_index + 1));
    let to_spin = gtk::SpinButton::with_range(1.0, f64::from(page_count), 1.0);
    to_spin.set_value(f64::from(page_index + 1));
    row.append(&label(&tr("From page")));
    row.append(&from_spin);
    row.append(&label(&tr("to page")));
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
                        note.set_text(&tr(
                            "Warning: this document is password-protected. The extracted PDF will NOT have that protection: anyone who receives the new file can open it without a password.",
                        ));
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
            encrypted_note.set_text(&tr(
                "Could not check whether this document is password-protected. If it is, the extracted PDF will not have that protection.",
            ));
            encrypted_note.set_visible(true);
        }
    }
    let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    actions.set_halign(gtk::Align::End);
    let cancel = gtk::Button::with_label(&tr("Cancel"));
    let extract = gtk::Button::with_label(&tr("Choose file and extract"));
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
            range_error_click.set_text(&trf(
                "The last page was smaller than the first. I swapped it to pages {from} to {to}; check and click again.",
                &[("from", from.to_string()), ("to", to.to_string())],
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
        .unwrap_or_else(|| tr("document"));
    let suggested = if from == to {
        trf(
            "{stem}-page-{from}.pdf",
            &[("stem", stem.clone()), ("from", from.to_string())],
        )
    } else {
        trf(
            "{stem}-pages-{from}-{to}.pdf",
            &[
                ("stem", stem),
                ("from", from.to_string()),
                ("to", to.to_string()),
            ],
        )
    };
    let dialog = gtk::FileDialog::builder()
        .title(tr("Save extracted pages as PDF"))
        .accept_label(tr("Save"))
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
                Err(error) if crate::dialogs::is_dialog_cancelled(&error) => {}
                Err(error) => controller.show_error_dialog(
                    &tr("Extract pages"),
                    &trf(
                        "Could not open the file chooser: {error}",
                        &[("error", error.to_string())],
                    ),
                ),
            }
        },
    );
}

/// Opções fiéis ao tamanho de cada página: modo preservar
/// tamanhos (cada página na sua folha, inclusive deitada — papel
/// e orientação não mandam), 100%. Documento com tamanhos mistos
/// não sai cortado/em branco na folha da primeira página.
pub(crate) fn extract_options(
    from: u32,
    to: u32,
    overwrite: bool,
    encrypted: bool,
) -> PrintOptions {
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
    controller.show_status(&tr("Extracting pages…"));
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
                    controller.show_toast(&tr("Pages extracted to the new PDF."));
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
                        .show_error_dialog(&tr("Could not extract the pages"), &failure.message);
                    controller.show_status(&tr("Page extraction was not completed."));
                }
                false
            }
            Some(Err(std::sync::mpsc::TryRecvError::Disconnected)) => {
                if let Some(controller) = weak.upgrade() {
                    controller.show_error_dialog(
                        &tr("Could not extract the pages"),
                        &tr("Extraction was interrupted before it finished. Try again."),
                    );
                    controller.show_status(&tr("Page extraction was not completed."));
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
            &tr("Could not extract the pages"),
            &tr("Could not start the extraction on this computer. Close heavy programs and try again."),
        );
        controller.show_status(&tr("Page extraction was not completed."));
    }
}

/// Copiar a página atual como imagem para a área de
/// transferência (menu/atalho), no tamanho normal de 150 dpi —
/// colar em conversa, e-mail ou documento sem salvar arquivo.
/// Permissão de cópia conferida antes, como salvar imagem.
pub(crate) fn copy_page_image(controller: &Rc<ViewerController>) {
    let Some((path, page_index, _)) = current_document(controller) else {
        controller.show_toast(&tr("Open a PDF before copying the page as an image."));
        return;
    };
    crate::page_interaction::with_copy_permission(controller, path, page_index, |controller| {
        copy_page_image_allowed(controller);
    });
}

fn copy_page_image_allowed(controller: &Rc<ViewerController>) {
    let Some((path, page_index, _)) = current_document(controller) else {
        controller.show_toast(&tr("Open a PDF before copying the page as an image."));
        return;
    };
    let (rotation, mirrored) = {
        let state = controller.runtime.state.borrow();
        (state.rotation, state.mirrored)
    };
    controller.show_status(&tr("Generating the page image…"));
    let receiver_slot: crate::ui_dispatch::ReplyReceiver<crate::engine::ThumbnailImage> =
        Rc::new(RefCell::new(None));
    let slot = receiver_slot.clone();
    let weak = Rc::downgrade(controller);
    let token = crate::ui_dispatch::register(Rc::new(move || {
        let result = slot.borrow().as_ref().map(|rx| rx.try_recv());
        match result {
            Some(Ok(Ok(image))) => {
                if let Some(controller) = weak.upgrade() {
                    // Copiar acompanha a vista, como a rotação.
                    let image = if mirrored {
                        flip_image_horizontally(image)
                    } else {
                        image
                    };
                    let (width, height) = (image.width, image.height);
                    match texture_from_image(image) {
                        Some(texture) => {
                            controller.widgets.area.clipboard().set_texture(&texture);
                            controller.show_status(&trf(
                                "Page image copied ({width} × {height} pixels). Paste it anywhere with Ctrl+V.",
                                &[
                                    ("width", width.to_string()),
                                    ("height", height.to_string()),
                                ],
                            ));
                            controller.show_toast(&tr("Page image copied."));
                        }
                        None => controller.show_error_dialog(
                            &tr("Could not copy the page as an image"),
                            &tr("The page image came back in an unexpected size. Try again in a moment."),
                        ),
                    }
                }
                false
            }
            Some(Ok(Err(error))) => {
                if let Some(controller) = weak.upgrade() {
                    controller.show_error_dialog(
                        &tr("Could not copy the page as an image"),
                        &trf(
                            "Could not generate the page image: {error}",
                            &[("error", error.to_string())],
                        ),
                    );
                }
                false
            }
            Some(Err(std::sync::mpsc::TryRecvError::Disconnected)) => {
                if let Some(controller) = weak.upgrade() {
                    controller.show_toast(&tr(
                        "Image generation was interrupted before it finished. Try again.",
                    ));
                }
                false
            }
            _ => true,
        }
    }));
    let rx = controller.services.poppler.page_image(
        controller.runtime.id,
        path,
        page_index,
        image_dpi_for_size_index(DEFAULT_IMAGE_SIZE_INDEX) / 72.0,
        rotation,
        crate::ui_dispatch::wake_fn(token),
    );
    *receiver_slot.borrow_mut() = Some(rx);
}

/// Inverte os pixels na horizontal (vista espelhada): cada
/// linha troca a ordem dos pixels de 4 bytes, respeitando o
/// stride. Tamanho inesperado devolve a imagem como veio.
fn flip_image_horizontally(
    mut image: crate::engine::ThumbnailImage,
) -> crate::engine::ThumbnailImage {
    let width = image.width.max(0) as usize;
    let height = image.height.max(0) as usize;
    let stride = image.stride.max(0) as usize;
    if width == 0 || stride < width * 4 || image.pixels.len() < stride * height {
        return image;
    }
    for row in 0..height {
        let line = &mut image.pixels[row * stride..row * stride + width * 4];
        for left in 0..width / 2 {
            let right = width - 1 - left;
            for byte in 0..4 {
                line.swap(left * 4 + byte, right * 4 + byte);
            }
        }
    }
    image
}

/// Pixels do serviço (ARGB32 do Cairo) como textura para a área
/// de transferência — mesmo formato da textura da página.
fn texture_from_image(image: crate::engine::ThumbnailImage) -> Option<gtk::gdk::MemoryTexture> {
    if image.width <= 0 || image.height <= 0 || image.stride < image.width.saturating_mul(4) {
        return None;
    }
    let bytes = gtk::glib::Bytes::from_owned(image.pixels);
    Some(gtk::gdk::MemoryTexture::new(
        image.width,
        image.height,
        gtk::gdk::MemoryFormat::B8g8r8a8Premultiplied,
        &bytes,
        image.stride as usize,
    ))
}

/// Página atual como imagem PNG, com escolha simples de tamanho.
/// Permissão de cópia conferida antes: PDF que proíbe cópia não
/// sai como imagem (respeitar sempre), com aviso claro.
pub(crate) fn show_page_image_dialog(controller: &Rc<ViewerController>) {
    let Some((path, page_index, _)) = current_document(controller) else {
        controller.show_toast(&tr("Open a PDF before saving the page as an image."));
        return;
    };
    crate::page_interaction::with_copy_permission(controller, path, page_index, |controller| {
        show_page_image_dialog_allowed(controller);
    });
}

fn show_page_image_dialog_allowed(controller: &Rc<ViewerController>) {
    let Some((path, page_index, _)) = current_document(controller) else {
        controller.show_toast(&tr("Open a PDF before saving the page as an image."));
        return;
    };
    let (dialog, root) = dialog_window(controller, &tr("Save page as image"));
    root.append(&label(&trf(
        "Save page {page} as a PNG image. The original PDF is not changed.",
        &[("page", (page_index + 1).to_string())],
    )));
    // Ordem natural crescente; o padrão continua o normal (150).
    let size_labels = [
        tr("Small size (96 dpi) — light file"),
        tr("Normal size (150 dpi) — for sharing"),
        tr("Large size (300 dpi) — for printing/OCR"),
    ];
    let sizes =
        gtk::DropDown::from_strings(&size_labels.iter().map(String::as_str).collect::<Vec<_>>());
    sizes.set_selected(DEFAULT_IMAGE_SIZE_INDEX);
    root.append(&sizes);
    let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    actions.set_halign(gtk::Align::End);
    let cancel = gtk::Button::with_label(&tr("Cancel"));
    let save = gtk::Button::with_label(&tr("Choose file and save"));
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
        let dpi = image_dpi_for_size_index(sizes.selected());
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
        .unwrap_or_else(|| tr("document"));
    let suggested = trf(
        "{stem}-page-{page}.png",
        &[("stem", stem), ("page", (page_index + 1).to_string())],
    );
    let dialog = gtk::FileDialog::builder()
        .title(tr("Save page as PNG image"))
        .accept_label(tr("Save"))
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
                Err(error) if crate::dialogs::is_dialog_cancelled(&error) => {}
                Err(error) => controller.show_error_dialog(
                    &tr("Save page as image"),
                    &trf(
                        "Could not open the file chooser: {error}",
                        &[("error", error.to_string())],
                    ),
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
            &tr("Save page as image"),
            &tr("The destination file is the document itself. Choose another name so you do not lose the original."),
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
    let (rotation, mirrored) = {
        let state = controller.runtime.state.borrow();
        (state.rotation, state.mirrored)
    };
    controller.show_status(&tr("Generating the page image…"));
    let receiver_slot: crate::ui_dispatch::ReplyReceiver<crate::engine::ThumbnailImage> =
        Rc::new(RefCell::new(None));
    let slot = receiver_slot.clone();
    let weak = Rc::downgrade(controller);
    let token = crate::ui_dispatch::register(Rc::new(move || {
        let result = slot.borrow().as_ref().map(|rx| rx.try_recv());
        match result {
            Some(Ok(Ok(image))) => {
                if let Some(controller) = weak.upgrade() {
                    let image = if mirrored {
                        flip_image_horizontally(image)
                    } else {
                        image
                    };
                    let (image_width, image_height) = (image.width, image.height);
                    match crate::ocr::encode_png(image)
                        .and_then(|png| write_atomic(&destination, &png))
                    {
                        Ok(()) => {
                            controller.show_status(&trf(
                                "Image saved ({width} × {height} pixels): {path}",
                                &[
                                    ("width", image_width.to_string()),
                                    ("height", image_height.to_string()),
                                    ("path", destination.display().to_string()),
                                ],
                            ));
                            controller.show_toast(&tr("Page image saved."));
                        }
                        Err(error) => {
                            controller.show_error_dialog(&tr("Could not save the image"), &error)
                        }
                    }
                }
                false
            }
            Some(Ok(Err(error))) => {
                if let Some(controller) = weak.upgrade() {
                    controller.show_error_dialog(
                        &tr("Could not save the image"),
                        &trf(
                            "Could not generate the page image: {error}",
                            &[("error", error.to_string())],
                        ),
                    );
                }
                false
            }
            Some(Err(std::sync::mpsc::TryRecvError::Disconnected)) => {
                if let Some(controller) = weak.upgrade() {
                    controller.show_error_dialog(
                        &tr("Could not save the image"),
                        &tr("Image generation was interrupted before it finished. Try again."),
                    );
                    controller.show_status(&tr("The page image was not saved."));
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
        .heading(tr("Replace the existing file?"))
        .body(trf(
            "A file with that name already exists:\n\n{path}\n\nReplace the current file with the new one?",
            &[("path", destination.display().to_string())],
        ))
        .build();
    dialog.add_response("cancel", &tr("Cancel"));
    dialog.add_response("replace", &tr("Replace file"));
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
        return Err(trf(
            "The destination folder does not exist: {path}.",
            &[("path", parent.display().to_string())],
        ));
    }
    let name = destination
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "pagina.png".to_string());
    let (temp, mut file) =
        crate::temp_file::create_private_temp(&parent, &format!(".{name}.bigpdfview-tmp-"), "")
            .map_err(|error| {
                trf(
                    "Could not write the image to the destination folder: {error}",
                    &[("error", error.to_string())],
                )
            })?;
    let write_result = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    if let Err(error) = write_result {
        let _ = std::fs::remove_file(&temp);
        return Err(trf(
            "Could not write the image to the destination folder: {error}",
            &[("error", error.to_string())],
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
        trf(
            "Could not finish writing the image: {error}",
            &[("error", error.to_string())],
        )
    })
}

#[cfg(test)]
mod tests {
    use super::{
        flip_image_horizontally, image_dpi_for_size_index, normalize_page_range,
        texture_from_image, write_atomic, DEFAULT_IMAGE_SIZE_INDEX,
    };

    #[test]
    fn image_sizes_grow_and_default_stays_normal() {
        // Lista em ordem natural crescente, padrão no normal.
        assert_eq!(image_dpi_for_size_index(0), 96.0);
        assert_eq!(image_dpi_for_size_index(1), 150.0);
        assert_eq!(image_dpi_for_size_index(2), 300.0);
        assert_eq!(image_dpi_for_size_index(DEFAULT_IMAGE_SIZE_INDEX), 150.0);
    }

    #[test]
    fn page_image_becomes_a_clipboard_texture() {
        use gtk4::prelude::TextureExt;
        let image = crate::engine::ThumbnailImage {
            width: 2,
            height: 3,
            stride: 8,
            pixels: vec![255; 24],
        };
        let texture = texture_from_image(image).expect("texture");
        assert_eq!((texture.width(), texture.height()), (2, 3));
        let broken = crate::engine::ThumbnailImage {
            width: 0,
            height: 3,
            stride: 0,
            pixels: Vec::new(),
        };
        assert!(texture_from_image(broken).is_none());
    }

    #[test]
    fn flip_image_horizontally_swaps_pixels_per_row() {
        let image = crate::engine::ThumbnailImage {
            width: 3,
            height: 2,
            stride: 12,
            pixels: vec![
                1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 6, 6, 6, 6,
            ],
        };
        let flipped = flip_image_horizontally(image);
        assert_eq!(
            flipped.pixels,
            vec![3, 3, 3, 3, 2, 2, 2, 2, 1, 1, 1, 1, 6, 6, 6, 6, 5, 5, 5, 5, 4, 4, 4, 4]
        );
    }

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
