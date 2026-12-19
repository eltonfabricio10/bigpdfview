//! OCR na interface: banner de oferta na página só-imagem,
//! execução fora da thread da tela (render pelo serviço,
//! Tesseract em thread própria), progresso e cancelamento sem
//! travar a leitura. O texto reconhecido fica em memória e
//! passa a valer para copiar e buscar.

use crate::app::ViewerController;
use gtk4::prelude::*;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

struct OcrOutcome {
    path: PathBuf,
    page_index: i32,
    language: String,
    page: crate::ocr::OcrPage,
}

/// Mostra/esconde o banner conforme a página atual: oferta na
/// página só-imagem ainda não reconhecida nem dispensada,
/// progresso/cancelar durante o OCR, nada nos outros casos.
pub(crate) fn refresh_banner(controller: &ViewerController) {
    let (path, page_index) = {
        let state = controller.state.borrow();
        (state.path.clone(), state.page_index)
    };
    let Some(path) = path else {
        controller.ocr_banner.set_visible(false);
        return;
    };
    let daily = controller.daily.borrow();
    if daily.ocr_cancel.is_some() {
        // Nomeia a página sendo reconhecida, não a atual: navegar
        // durante o OCR não muda o que está sendo feito.
        let ocr_page = daily.ocr_page.unwrap_or(page_index);
        controller.ocr_banner_label.set_text(&format!(
            "Reconhecendo o texto da página {}… Você pode continuar lendo; aviso quando terminar.",
            ocr_page + 1
        ));
        controller.ocr_banner_button.set_label("Cancelar OCR");
        controller.ocr_banner_dismiss.set_visible(false);
        controller.ocr_banner.set_visible(true);
        return;
    }
    // Informação guardada por página: no contínuo ela chegou
    // quando a página ainda era vizinha, e a oferta aparece
    // quando ela vira a atual. Página mista (cabeçalho digital +
    // corpo escaneado) também recebe a oferta.
    let info = daily.info_for(&path, page_index);
    let offer = info.is_some_and(|info| info.needs_ocr)
        && daily.ocr_for(&path, page_index).is_none()
        && !daily.ocr_dismissed.contains(&(path.clone(), page_index));
    let mixed = info.is_some_and(|info| info.has_text);
    drop(daily);
    if offer {
        controller.ocr_banner_label.set_text(if mixed {
            "Esta página tem pouco texto copiável e uma imagem grande — pode ser \
             escaneada com cabeçalho digital, e copiar traria só o cabeçalho. \
             Reconhecer o texto com OCR resolve isso, sem alterar o arquivo."
        } else {
            "Esta página parece escaneada (não tem texto para copiar ou buscar). \
             Reconhecer o texto com OCR resolve isso, sem alterar o arquivo."
        });
        controller
            .ocr_banner_button
            .set_label("Reconhecer texto (OCR)");
        controller.ocr_banner_dismiss.set_visible(true);
        controller.ocr_banner.set_visible(true);
    } else {
        controller.ocr_banner.set_visible(false);
    }
}

/// Botão principal do banner: reconhece, ou cancela se já está
/// reconhecendo.
pub(crate) fn banner_button_clicked(controller: &Rc<ViewerController>) {
    if let Some(cancel) = &controller.daily.borrow().ocr_cancel {
        cancel.store(true, Ordering::Relaxed);
        controller.show_status("Cancelando o OCR…");
        return;
    }
    start_ocr(controller);
}

/// "Agora não": dispensa a oferta nesta página (o menu continua
/// oferecendo o OCR quando a pessoa quiser).
pub(crate) fn banner_dismiss_clicked(controller: &ViewerController) {
    let (path, page_index) = {
        let state = controller.state.borrow();
        (state.path.clone(), state.page_index)
    };
    if let Some(path) = path {
        controller
            .daily
            .borrow_mut()
            .ocr_dismissed
            .insert((path, page_index));
    }
    controller.ocr_banner.set_visible(false);
    controller.show_status("Tudo bem. O OCR continua no menu, quando quiser.");
}

/// Reconhecer o texto da página atual (banner ou menu).
/// Permissão de cópia conferida antes de começar: PDF que proíbe
/// cópia não é reconhecido por OCR (respeitar sempre).
pub(crate) fn start_ocr(controller: &Rc<ViewerController>) {
    let (path, page_index) = {
        let state = controller.state.borrow();
        (state.path.clone(), state.page_index)
    };
    let Some(path) = path else {
        controller.show_toast("Abra um PDF antes de reconhecer texto (OCR).");
        return;
    };
    crate::page_interaction::with_copy_permission(controller, path, page_index, |controller| {
        start_ocr_allowed(controller);
    });
}

fn start_ocr_allowed(controller: &Rc<ViewerController>) {
    let (path, page_index, rotation) = {
        let state = controller.state.borrow();
        (state.path.clone(), state.page_index, state.rotation)
    };
    let Some(path) = path else {
        controller.show_toast("Abra um PDF antes de reconhecer texto (OCR).");
        return;
    };
    if controller.daily.borrow().ocr_cancel.is_some() {
        controller.show_toast("Já há um OCR em andamento. Aguarde terminar ou cancele no aviso.");
        return;
    }
    if let Some(existing) = controller.daily.borrow().ocr_for(&path, page_index) {
        if !existing.is_empty() {
            controller.show_toast(
                "Esta página já foi reconhecida. Selecione o texto para copiar ou busque no documento.",
            );
            return;
        }
    }
    // Tesseract ausente é explicação clara, nunca falha calada.
    let Some(tesseract) = crate::ocr::find_tesseract() else {
        controller.show_error_dialog(
            "Reconhecimento de texto (OCR) indisponível",
            crate::ocr::TESSERACT_MISSING_MESSAGE,
        );
        return;
    };
    let cancel = Arc::new(AtomicBool::new(false));
    {
        let mut daily = controller.daily.borrow_mut();
        daily.ocr_cancel = Some(cancel.clone());
        daily.ocr_page = Some(page_index);
    }
    refresh_banner(controller);
    controller.show_status(&format!(
        "Preparando a página {} para o OCR…",
        page_index + 1
    ));

    // Render em 300 dpi pelo serviço (atrás da página na tela:
    // não segura a leitura nem a virada de página).
    let receiver_slot: crate::ui_dispatch::ReplyReceiver<crate::engine::ThumbnailImage> =
        Rc::new(RefCell::new(None));
    let slot = receiver_slot.clone();
    let weak = Rc::downgrade(controller);
    let closure_path = path.clone();
    let token = crate::ui_dispatch::register(Rc::new(move || {
        let result = slot.borrow().as_ref().map(|rx| rx.try_recv());
        match result {
            Some(Ok(Ok(image))) => {
                if let Some(controller) = weak.upgrade() {
                    run_tesseract_thread(
                        &controller,
                        tesseract.clone(),
                        closure_path.clone(),
                        page_index,
                        rotation,
                        image,
                        cancel.clone(),
                    );
                }
                false
            }
            Some(Ok(Err(error))) => {
                if let Some(controller) = weak.upgrade() {
                    finish_ocr_error(
                        &controller,
                        &format!("Não foi possível preparar a página para o OCR: {error}"),
                    );
                }
                false
            }
            Some(Err(std::sync::mpsc::TryRecvError::Disconnected)) => {
                if let Some(controller) = weak.upgrade() {
                    finish_ocr_error(&controller, "O OCR foi interrompido antes de começar.");
                }
                false
            }
            _ => true,
        }
    }));
    let rx = controller.poppler.page_image(
        path.clone(),
        page_index,
        crate::ocr::OCR_SCALE,
        rotation,
        crate::ui_dispatch::wake_fn(token),
    );
    *receiver_slot.borrow_mut() = Some(rx);
}

/// Thread do Tesseract: idioma, processo externo com
/// cancelamento e leitura do TSV. A interface só recebe o
/// resultado pronto pelo acorde.
#[allow(clippy::too_many_arguments)]
fn run_tesseract_thread(
    controller: &Rc<ViewerController>,
    tesseract: PathBuf,
    path: PathBuf,
    page_index: i32,
    rotation: i32,
    image: crate::engine::ThumbnailImage,
    cancel: Arc<AtomicBool>,
) {
    let page_size =
        crate::page_paint::unrotated_page_size(controller, page_index).unwrap_or((595.0, 842.0));
    let (sender, receiver) = std::sync::mpsc::channel::<Result<OcrOutcome, String>>();
    let receiver_slot = Rc::new(RefCell::new(Some(receiver)));
    let slot = receiver_slot.clone();
    let weak = Rc::downgrade(controller);
    let token = crate::ui_dispatch::register(Rc::new(move || {
        let result = slot.borrow().as_ref().map(|rx| rx.try_recv());
        match result {
            Some(Ok(Ok(outcome))) => {
                if let Some(controller) = weak.upgrade() {
                    finish_ocr(&controller, outcome);
                }
                false
            }
            Some(Ok(Err(error))) => {
                if let Some(controller) = weak.upgrade() {
                    finish_ocr_error(&controller, &error);
                }
                false
            }
            Some(Err(std::sync::mpsc::TryRecvError::Disconnected)) => {
                if let Some(controller) = weak.upgrade() {
                    finish_ocr_error(&controller, "O OCR foi interrompido.");
                }
                false
            }
            _ => true,
        }
    }));
    let wake = crate::ui_dispatch::wake_fn(token);
    let spawned = std::thread::Builder::new()
        .name("gpdfview-ocr".into())
        .spawn(move || {
            let result = (|| -> Result<OcrOutcome, String> {
                let languages = crate::ocr::available_languages(&tesseract);
                let language = crate::ocr::choose_language(&languages).ok_or_else(|| {
                    "O Tesseract está instalado, mas sem idioma de reconhecimento. \
                     Instale o português com: sudo apt install tesseract-ocr-por"
                        .to_string()
                })?;
                let png = crate::ocr::encode_png(&image)?;
                // Pasta privada desta execução (nome imprevisível,
                // 0700, PNG 0600, criação exclusiva): outra aba não
                // mistura, outro usuário local não lê a página
                // escaneada, link plantado não é seguido. Some ao
                // terminar ou cancelar, com tudo dentro.
                let temp_dir = crate::temp_file::PrivateTempDir::create("gpdfview-ocr-")
                    .map_err(|error| format!("Não foi possível preparar o OCR: {error}"))?;
                let (png_path, mut png_file) =
                    crate::temp_file::create_private_temp(temp_dir.path(), "pagina-", ".png")
                        .map_err(|error| format!("Não foi possível preparar o OCR: {error}"))?;
                {
                    use std::io::Write;
                    png_file
                        .write_all(&png)
                        .map_err(|error| format!("Não foi possível preparar o OCR: {error}"))?;
                }
                drop(png_file);
                let tsv = crate::ocr::run_tesseract(&tesseract, &png_path, &language, &cancel)?;
                Ok(OcrOutcome {
                    path,
                    page_index,
                    language,
                    page: crate::ocr::parse_tsv(&tsv, crate::ocr::OCR_SCALE, page_size, rotation),
                })
            })();
            let _ = sender.send(result);
            wake();
        });
    if spawned.is_err() {
        // Thread que não nasce não deixa "Reconhecendo…" eterno:
        // erro visível em português e estado limpo.
        crate::ui_dispatch::unregister(token);
        finish_ocr_error(
            controller,
            "Não foi possível iniciar o reconhecimento de texto neste computador. \
             Feche programas pesados e tente de novo.",
        );
    }
}

fn finish_ocr(controller: &Rc<ViewerController>, outcome: OcrOutcome) {
    let word_count = outcome.page.words.len();
    {
        let mut daily = controller.daily.borrow_mut();
        daily.ocr_cancel = None;
        daily.ocr_page = None;
        daily
            .ocr
            .insert((outcome.path.clone(), outcome.page_index), outcome.page);
    }
    refresh_banner(controller);
    if word_count == 0 {
        controller.show_error_dialog(
            "Nenhum texto reconhecido",
            "O OCR terminou, mas não reconheceu texto nesta página. \
             Se ela é uma foto ou desenho, isso é esperado. \
             Se é documento escaneado, confira se a página está legível e tente de novo pelo menu.",
        );
        controller.show_status("OCR terminou sem reconhecer texto nesta página.");
        return;
    }
    let language_note = if outcome.language == "por" {
        String::new()
    } else {
        format!(
            " (idioma usado: {}; para português, instale tesseract-ocr-por)",
            outcome.language
        )
    };
    controller.show_status(&format!(
        "Texto da página {} reconhecido{language_note}. Selecione para copiar ou busque no documento.",
        outcome.page_index + 1
    ));
    controller.show_toast("Texto reconhecido. Agora dá para copiar e buscar nesta página.");
}

fn finish_ocr_error(controller: &Rc<ViewerController>, message: &str) {
    {
        let mut daily = controller.daily.borrow_mut();
        daily.ocr_cancel = None;
        daily.ocr_page = None;
    }
    refresh_banner(controller);
    if message == "OCR cancelado." {
        controller.show_status("OCR cancelado. A página continua como estava.");
        controller.show_toast("OCR cancelado.");
    } else {
        controller.show_error_dialog("Reconhecimento de texto (OCR)", message);
        controller.show_status("O OCR não foi concluído.");
    }
}
