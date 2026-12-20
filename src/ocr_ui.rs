//! OCR na interface: banner de oferta na página só-imagem,
//! execução fora da thread da tela (render pelo serviço,
//! Tesseract em thread própria), progresso e cancelamento sem
//! travar a leitura. O texto reconhecido passa a valer para
//! copiar e buscar, e fica guardado em cache no disco
//! (`ocr_cache`) para reabrir sem reconhecer de novo — só em
//! documento sem senha e com cópia permitida; protegido vive
//! só na memória da sessão, como antes.

use crate::app::ViewerController;
use crate::i18n::{tr, trf};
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
    /// Identidade do arquivo quando o OCR começou: se o
    /// documento mudar no disco no meio, o cache não grava
    /// texto do conteúdo antigo sobre o novo.
    fingerprint: Option<(u128, u64)>,
    /// Pode ir para o cache em disco? Conferido no começo:
    /// configuração ligada, cópia permitida e sem criptografia.
    cache_allowed: bool,
    /// No automático, idioma da interface sem pacote que fez o
    /// OCR usar outro — nomeado no aviso final.
    missing_interface: Option<String>,
    page: crate::ocr::OcrPage,
}

/// Mostra/esconde o banner. A oferta de OCR é pelo arquivo
/// inteiro, não pela página: só aparece quando a amostragem do
/// documento diz que praticamente nada é copiável (escaneado de
/// verdade). Documento digital ou misto com texto copiável não
/// ganha aviso página a página. A oferta é uma por documento na
/// sessão: dispensar (ou aceitar) não faz voltar na página
/// seguinte; o menu continua oferecendo quando a pessoa quiser.
pub(crate) fn refresh_banner(controller: &Rc<ViewerController>) {
    let (path, page_index) = {
        let state = controller.runtime.state.borrow();
        (state.path.clone(), state.page_index)
    };
    let Some(path) = path else {
        controller.widgets.ocr_banner.set_visible(false);
        return;
    };
    let daily = controller.runtime.daily.borrow();
    if daily.ocr_cancel.is_some() {
        // Nomeia a página sendo reconhecida, não a atual: navegar
        // durante o OCR não muda o que está sendo feito.
        let ocr_page = daily.ocr_page.unwrap_or(page_index);
        controller.widgets.ocr_banner_label.set_text(&trf(
            "Recognizing the text on page {page}… You can keep reading; I will let you know when it finishes.",
            &[("page", (ocr_page + 1).to_string())],
        ));
        controller
            .widgets
            .ocr_banner_button
            .set_label(&tr("Cancel OCR"));
        controller.widgets.ocr_banner_dismiss.set_visible(false);
        controller.widgets.ocr_banner.set_visible(true);
        return;
    }
    let info = daily.info_for(&path, page_index);
    let page_needs_ocr = info.is_some_and(|info| info.needs_ocr);
    let dismissed = daily.ocr_dismissed.contains(&path);
    let survey = daily.ocr_survey.get(&path).copied();
    let survey_requested = daily.ocr_survey_requested.contains(&path);
    let already_recognized = daily.ocr_for(&path, page_index).is_some();
    // Cache em disco ainda não conferido nesta aba: não oferecer
    // OCR que talvez já esteja reconhecido — o banner piscaria
    // e sumiria quando o cache carregasse. Documento protegido
    // não usa cache, então não espera nada.
    let cache_pending =
        crate::session::with_current_app_settings(|settings| settings.ocr_cache_enabled)
            && !daily.ocr_cache_checked.contains(&path)
            && daily.ocr_cache_allowed(&path) != Some(false)
            && crate::ocr_cache::cache_exists(&path);
    drop(daily);
    if page_needs_ocr && !dismissed && survey.is_none() && !survey_requested {
        // Antes de oferecer, confere o arquivo inteiro: página
        // escaneada dentro de documento com texto não é motivo
        // para banner. Sem resposta ainda, nada aparece.
        request_text_survey(controller, path.clone());
    }
    let offer = page_needs_ocr
        && !dismissed
        && survey == Some(true)
        && !already_recognized
        && !cache_pending;
    if offer {
        controller.widgets.ocr_banner_label.set_text(&tr(
            "This document looks scanned: practically none of it has text to copy or search. OCR recognizes the text without changing the file.",
        ));
        controller
            .widgets
            .ocr_banner_button
            .set_label(&tr("Recognize text (OCR)"));
        controller.widgets.ocr_banner_dismiss.set_visible(true);
        controller.widgets.ocr_banner.set_visible(true);
    } else {
        controller.widgets.ocr_banner.set_visible(false);
    }
}

/// Pede a amostragem de texto do arquivo inteiro ao serviço e,
/// quando ela voltar, reavalia o banner. Erro na amostragem não
/// vira banner nem silêncio eterno: marca como "tem texto" para
/// não insistir (o OCR manual pelo menu continua disponível).
fn request_text_survey(controller: &Rc<ViewerController>, path: PathBuf) {
    controller
        .runtime
        .daily
        .borrow_mut()
        .ocr_survey_requested
        .insert(path.clone());
    let receiver_slot: crate::ui_dispatch::ReplyReceiver<bool> = Rc::new(RefCell::new(None));
    let slot = receiver_slot.clone();
    let weak = Rc::downgrade(controller);
    let request_path = path.clone();
    let token = crate::ui_dispatch::register(Rc::new(move || {
        let result = slot.borrow().as_ref().map(|rx| rx.try_recv());
        match result {
            Some(Ok(result)) => {
                if let Some(controller) = weak.upgrade() {
                    {
                        let mut daily = controller.runtime.daily.borrow_mut();
                        daily.ocr_survey_requested.remove(&request_path);
                        daily
                            .ocr_survey
                            .insert(request_path.clone(), result.unwrap_or(false));
                    }
                    refresh_banner(&controller);
                }
                false
            }
            Some(Err(std::sync::mpsc::TryRecvError::Disconnected)) => {
                if let Some(controller) = weak.upgrade() {
                    let mut daily = controller.runtime.daily.borrow_mut();
                    daily.ocr_survey_requested.remove(&request_path);
                    daily.ocr_survey.insert(request_path.clone(), false);
                }
                false
            }
            _ => true,
        }
    }));
    let rx = controller.services.poppler.document_text_survey(
        controller.runtime.id,
        path,
        crate::ui_dispatch::wake_fn(token),
    );
    *receiver_slot.borrow_mut() = Some(rx);
}

/// Botão principal do banner: reconhece, ou cancela se já está
/// reconhecendo.
pub(crate) fn banner_button_clicked(controller: &Rc<ViewerController>) {
    if let Some(cancel) = &controller.runtime.daily.borrow().ocr_cancel {
        cancel.store(true, Ordering::Relaxed);
        controller.show_status(&tr("Canceling OCR…"));
        return;
    }
    start_ocr(controller);
}

/// "Agora não": dispensa a oferta neste documento, na sessão
/// inteira (o menu continua oferecendo o OCR quando quiser).
pub(crate) fn banner_dismiss_clicked(controller: &ViewerController) {
    let path = controller.runtime.state.borrow().path.clone();
    if let Some(path) = path {
        controller.runtime.daily.borrow_mut().dismiss_ocr(path);
    }
    controller.widgets.ocr_banner.set_visible(false);
    controller.show_status(&tr(
        "All right. OCR remains in the menu whenever you want it.",
    ));
}

/// Reconhecer o texto da página atual (banner ou menu).
/// Permissão de cópia conferida antes de começar: PDF que proíbe
/// cópia não é reconhecido por OCR (respeitar sempre).
pub(crate) fn start_ocr(controller: &Rc<ViewerController>) {
    let (path, page_index) = {
        let state = controller.runtime.state.borrow();
        (state.path.clone(), state.page_index)
    };
    let Some(path) = path else {
        controller.show_toast(&tr("Open a PDF before recognizing text (OCR)."));
        return;
    };
    crate::page_interaction::with_copy_permission(controller, path, page_index, |controller| {
        start_ocr_allowed(controller);
    });
}

fn start_ocr_allowed(controller: &Rc<ViewerController>) {
    let (path, page_index, rotation) = {
        let state = controller.runtime.state.borrow();
        (state.path.clone(), state.page_index, state.rotation)
    };
    let Some(path) = path else {
        controller.show_toast(&tr("Open a PDF before recognizing text (OCR)."));
        return;
    };
    if controller.runtime.daily.borrow().ocr_cancel.is_some() {
        controller.show_toast(&tr(
            "OCR is already running. Wait for it to finish or cancel it in the notice.",
        ));
        return;
    }
    if let Some(existing) = controller.runtime.daily.borrow().ocr_for(&path, page_index) {
        if !existing.is_empty() {
            controller.show_toast(&tr(
                "This page has already been recognized. Select the text to copy it or search in the document.",
            ));
            return;
        }
    }
    // Tesseract ausente é explicação clara, nunca falha calada.
    let Some(tesseract) = crate::ocr::find_tesseract() else {
        controller.show_error_dialog(
            &tr("Text recognition (OCR) unavailable"),
            &crate::ocr::tesseract_missing_message(),
        );
        return;
    };
    // Cache de outras páginas deste documento, se houver, entra
    // em paralelo: buscar/copiar nelas não espera este OCR.
    maybe_load_ocr_cache(controller);
    // Idioma resolvido antes de começar: escolha sem pacote é
    // aviso claro com o que instalar, sem renderizar à toa.
    let settings = crate::session::current_app_settings();
    let preference = settings.ocr_language.clone();
    // Para o cache: identidade do arquivo agora e elegibilidade
    // conferida (cópia permitida, sem criptografia, ligado nas
    // Configurações). Documento protegido reconhece só em
    // memória, como sempre foi.
    let fingerprint = crate::cache::file_fingerprint(&path);
    let cache_allowed = settings.ocr_cache_enabled
        && controller.runtime.daily.borrow().ocr_cache_allowed(&path) == Some(true);
    let installed = crate::ocr::available_languages(&tesseract);
    let resolved = match crate::ocr_language::resolve(
        &preference,
        &installed,
        crate::ocr_language::interface_code(),
    ) {
        Ok(resolved) => resolved,
        Err(error) => {
            controller
                .show_error_dialog(&tr("Text recognition (OCR) unavailable"), &error.message());
            return;
        }
    };
    let cancel = Arc::new(AtomicBool::new(false));
    {
        let mut daily = controller.runtime.daily.borrow_mut();
        // Aceitou uma vez: a oferta não volta a cada página.
        daily.dismiss_ocr(path.clone());
        daily.ocr_cancel = Some(cancel.clone());
        daily.ocr_page = Some(page_index);
    }
    refresh_banner(controller);
    controller.show_status(&trf(
        "Preparing page {page} for OCR…",
        &[("page", (page_index + 1).to_string())],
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
                        resolved.clone(),
                        fingerprint,
                        cache_allowed,
                    );
                }
                false
            }
            Some(Ok(Err(error))) => {
                if let Some(controller) = weak.upgrade() {
                    finish_ocr_error(
                        &controller,
                        &trf(
                            "Could not prepare the page for OCR: {error}",
                            &[("error", error.to_string())],
                        ),
                    );
                }
                false
            }
            Some(Err(std::sync::mpsc::TryRecvError::Disconnected)) => {
                if let Some(controller) = weak.upgrade() {
                    finish_ocr_error(&controller, &tr("OCR was interrupted before it started."));
                }
                false
            }
            _ => true,
        }
    }));
    let rx = controller.services.poppler.page_image(
        controller.runtime.id,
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
    resolved: crate::ocr_language::Resolved,
    fingerprint: Option<(u128, u64)>,
    cache_allowed: bool,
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
                    finish_ocr_error(&controller, &tr("OCR was interrupted."));
                }
                false
            }
            _ => true,
        }
    }));
    let wake = crate::ui_dispatch::wake_fn(token);
    let spawned = std::thread::Builder::new()
        .name("bigpdfview-ocr".into())
        .spawn(move || {
            let result = (|| -> Result<OcrOutcome, String> {
                let language = resolved.code.clone();
                let png = crate::ocr::encode_png(image)?;
                // Pasta privada desta execução (nome imprevisível,
                // 0700, PNG 0600, criação exclusiva): outra aba não
                // mistura, outro usuário local não lê a página
                // escaneada, link plantado não é seguido. Some ao
                // terminar ou cancelar, com tudo dentro.
                let temp_dir = crate::temp_file::PrivateTempDir::create("bigpdfview-ocr-")
                    .map_err(|error| {
                        trf(
                            "Could not prepare OCR: {error}",
                            &[("error", error.to_string())],
                        )
                    })?;
                let (png_path, mut png_file) =
                    crate::temp_file::create_private_temp(temp_dir.path(), "page-", ".png")
                        .map_err(|error| {
                            trf(
                                "Could not prepare OCR: {error}",
                                &[("error", error.to_string())],
                            )
                        })?;
                {
                    use std::io::Write;
                    png_file.write_all(&png).map_err(|error| {
                        trf(
                            "Could not prepare OCR: {error}",
                            &[("error", error.to_string())],
                        )
                    })?;
                }
                drop(png_file);
                let tsv = crate::ocr::run_tesseract(&tesseract, &png_path, &language, &cancel)?;
                Ok(OcrOutcome {
                    path,
                    page_index,
                    language,
                    fingerprint,
                    cache_allowed,
                    missing_interface: resolved.missing_interface.clone(),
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
            &tr(
                "Could not start text recognition on this computer. Close heavy programs and try again.",
            ),
        );
    }
}

fn finish_ocr(controller: &Rc<ViewerController>, outcome: OcrOutcome) {
    let word_count = outcome.page.words.len();
    // Cache em disco fora da thread da tela: mesclar com o que
    // já havia pode reler/gravar megabytes. Falha é silenciosa
    // de propósito — cache é conveniência, o OCR já vale em
    // memória e nada aqui pode virar erro modal.
    if outcome.cache_allowed {
        if let (Some(dir), Some(fingerprint)) = (crate::ocr_cache::cache_dir(), outcome.fingerprint)
        {
            let page_count = {
                let state = controller.runtime.state.borrow();
                (state.path.as_ref() == Some(&outcome.path) && state.page_count > 0)
                    .then_some(state.page_count)
            };
            let path = outcome.path.clone();
            let language = outcome.language.clone();
            let page_index = outcome.page_index;
            let page = outcome.page.clone();
            let _ = std::thread::Builder::new()
                .name("bigpdfview-ocr-cache".into())
                .spawn(move || {
                    crate::ocr_cache::save_page(
                        &dir,
                        &path,
                        fingerprint,
                        &language,
                        page_index,
                        &page,
                        page_count,
                    );
                });
        }
    }
    {
        let mut daily = controller.runtime.daily.borrow_mut();
        daily.ocr_cancel = None;
        daily.ocr_page = None;
        if let Some(fingerprint) = outcome.fingerprint {
            daily
                .ocr_fingerprints
                .insert(outcome.path.clone(), fingerprint);
        }
        daily.store_ocr(outcome.path.clone(), outcome.page_index, outcome.page);
    }
    refresh_banner(controller);
    if word_count == 0 {
        controller.show_error_dialog(
            &tr("No text recognized"),
            &tr("OCR finished, but did not recognize any text on this page. If it is a photo or drawing, that is expected. If it is a scanned document, check that the page is legible and try again from the menu."),
        );
        controller.show_status(&tr("OCR finished without recognizing text on this page."));
        return;
    }
    let status = match &outcome.missing_interface {
        Some(missing) => trf(
            "Text on page {page} recognized with {language}, because the {wanted} package is not installed ({arch_package} on Arch, {apt_package} on Ubuntu/Debian). Select to copy or search in the document.",
            &[
                ("page", (outcome.page_index + 1).to_string()),
                (
                    "language",
                    crate::ocr_language::display_name(&outcome.language),
                ),
                ("wanted", crate::ocr_language::display_name(missing)),
                (
                    "arch_package",
                    crate::ocr_language::arch_package(missing),
                ),
                ("apt_package", crate::ocr_language::apt_package(missing)),
            ],
        ),
        None if outcome.language == crate::ocr_language::interface_code() => trf(
            "Text on page {page} recognized. Select to copy or search in the document.",
            &[("page", (outcome.page_index + 1).to_string())],
        ),
        None => trf(
            "Text on page {page} recognized (language used: {language}). Select to copy or search in the document.",
            &[
                ("page", (outcome.page_index + 1).to_string()),
                (
                    "language",
                    crate::ocr_language::display_name(&outcome.language),
                ),
            ],
        ),
    };
    controller.show_status(&status);
    controller.show_toast(&tr(
        "Text recognized. Now you can copy and search on this page.",
    ));
}

fn finish_ocr_error(controller: &Rc<ViewerController>, message: &str) {
    {
        let mut daily = controller.runtime.daily.borrow_mut();
        daily.ocr_cancel = None;
        daily.ocr_page = None;
    }
    refresh_banner(controller);
    if message == tr("OCR cancelled.") {
        controller.show_status(&tr("OCR cancelled. The page remains as it was."));
        controller.show_toast(&tr("OCR cancelled."));
    } else {
        controller.show_error_dialog(&tr("Text recognition (OCR)"), message);
        controller.show_status(&tr("OCR was not completed."));
    }
}

/// Idiomas do Tesseract desta máquina, detectados uma vez por
/// execução: a conferência de idioma do cache roda a cada
/// documento aberto e não pode disparar processo por aba.
/// Instalar pacote com o programa aberto vale na próxima
/// abertura dele para esta conferência (o OCR em si continua
/// detectando na hora, como sempre).
fn installed_languages_cached() -> Vec<String> {
    static INSTALLED: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    INSTALLED
        .get_or_init(|| {
            crate::ocr::find_tesseract()
                .map(|tesseract| crate::ocr::available_languages(&tesseract))
                .unwrap_or_default()
        })
        .clone()
}

/// O cache guardado serve para a preferência atual? Idioma
/// resolvido igual ao guardado, sim. Sem Tesseract ou com a
/// escolha sem pacote, o cache vale mesmo assim: copiar/buscar
/// do reconhecido é melhor que nada, e o OCR nem rodaria.
/// Trocar a preferência para outro idioma instalado faz o cache
/// antigo não carregar — o banner oferece reconhecer de novo e
/// a gravação substitui, sem misturar idiomas.
fn cache_language_serves(preference: &str, cached_language: &str) -> bool {
    let installed = installed_languages_cached();
    match crate::ocr_language::resolve(
        preference,
        &installed,
        crate::ocr_language::interface_code(),
    ) {
        Ok(resolved) => resolved.code == cached_language,
        Err(_) => true,
    }
}

/// Carrega o cache de OCR do documento atual, se houver e se
/// puder: configuração ligada, cópia permitida e sem
/// criptografia conferidos, uma vez por aba/documento. Leitura
/// fora da thread da tela; abertura e leitura nunca esperam.
/// Chamado quando a página é apresentada e quando a informação
/// de permissão chega — quem chegar por último com a
/// elegibilidade conferida dispara.
pub(crate) fn maybe_load_ocr_cache(controller: &Rc<ViewerController>) {
    let (path, page_index) = {
        let state = controller.runtime.state.borrow();
        (state.path.clone(), state.page_index)
    };
    let Some(path) = path else { return };
    let settings = crate::session::current_app_settings();
    if !settings.ocr_cache_enabled {
        return;
    }
    let Some(fingerprint) = crate::cache::file_fingerprint(&path) else {
        return;
    };
    {
        let mut daily = controller.runtime.daily.borrow_mut();
        // Arquivo trocado no disco desde o reconhecimento em
        // memória: descarta o velho antes de qualquer uso.
        if daily
            .ocr_fingerprints
            .get(&path)
            .is_some_and(|known| *known != fingerprint)
        {
            daily.forget_ocr(&path);
        }
        if daily.ocr_cache_checked.contains(&path) || daily.ocr_cache_allowed(&path) != Some(true) {
            return;
        }
        daily.ocr_cache_checked.insert(path.clone());
        daily.ocr_fingerprints.insert(path.clone(), fingerprint);
    }
    let Some(dir) = crate::ocr_cache::cache_dir() else {
        return;
    };
    let preference = settings.ocr_language.clone();
    let (sender, receiver) =
        std::sync::mpsc::channel::<Result<Option<crate::ocr_cache::CachedOcr>, String>>();
    let receiver_slot = Rc::new(RefCell::new(Some(receiver)));
    let slot = receiver_slot.clone();
    let weak = Rc::downgrade(controller);
    let request_path = path.clone();
    let token = crate::ui_dispatch::register(Rc::new(move || {
        let result = slot.borrow().as_ref().map(|rx| rx.try_recv());
        match result {
            Some(Ok(Ok(cached))) => {
                if let Some(controller) = weak.upgrade() {
                    apply_loaded_cache(&controller, &request_path, page_index, cached);
                }
                false
            }
            Some(Ok(Err(_))) | Some(Err(std::sync::mpsc::TryRecvError::Disconnected)) => {
                // Sem cache desta vez; o banner volta a poder
                // oferecer o OCR normalmente.
                if let Some(controller) = weak.upgrade() {
                    refresh_banner(&controller);
                }
                false
            }
            _ => true,
        }
    }));
    let wake = crate::ui_dispatch::wake_fn(token);
    let spawned = std::thread::Builder::new()
        .name("bigpdfview-ocr-cache".into())
        .spawn(move || {
            let cached = crate::ocr_cache::load(&dir, &path, fingerprint)
                .filter(|cached| cache_language_serves(&preference, &cached.language));
            let _ = sender.send(Ok(cached));
            wake();
        });
    if spawned.is_err() {
        crate::ui_dispatch::unregister(token);
        refresh_banner(controller);
    }
}

/// Cache lido chegou: mescla só as páginas que ainda não estão
/// em memória (OCR fresco da sessão vence), com as mais perto
/// da página atual entrando por último para o teto de memória
/// despejar as distantes, não as que a pessoa está lendo.
fn apply_loaded_cache(
    controller: &Rc<ViewerController>,
    path: &PathBuf,
    page_index: i32,
    cached: Option<crate::ocr_cache::CachedOcr>,
) {
    let current = controller.runtime.state.borrow().path.clone();
    if current.as_ref() != Some(path) {
        // Trocou de documento enquanto lia: desmarca para
        // conferir de novo se voltar a este arquivo.
        controller
            .runtime
            .daily
            .borrow_mut()
            .ocr_cache_checked
            .remove(path);
        return;
    }
    let mut loaded = 0usize;
    if let Some(cached) = cached {
        let mut daily = controller.runtime.daily.borrow_mut();
        // Elegibilidade reconferida na chegada: se algo mudou,
        // texto de documento protegido não entra.
        if daily.ocr_cache_allowed(path) == Some(true) {
            let mut pages = cached.pages;
            pages.sort_by_key(|(index, _)| std::cmp::Reverse((index - page_index).abs()));
            for (index, page) in pages {
                if daily.ocr_for(path, index).is_none() {
                    daily.store_ocr(path.clone(), index, page);
                    loaded += 1;
                }
            }
        }
    }
    if loaded > 0 {
        controller.show_routine_status(&crate::i18n::ntr(
            "Recognized text for 1 page loaded from cache. You can copy and search without running OCR again.",
            "Recognized text for {count} pages loaded from cache. You can copy and search without running OCR again.",
            loaded as u64,
            &[("count", loaded.to_string())],
        ));
        controller.widgets.area.queue_draw();
    }
    refresh_banner(controller);
}
