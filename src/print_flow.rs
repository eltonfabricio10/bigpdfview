//! Fluxo guiado depois do envio: frente e verso manual em duas
//! passadas, pergunta antes de sobrescrever o PDF salvo e o destino
//! de cada resultado que volta do serviço de impressão.
//!
//! Cada envio registra uma [`PrintExpectation`] na fila do
//! controlador, na ordem em que foi enviado (o serviço é FIFO).
//! Assim o resultado da frente nunca é confundido com o de outro
//! trabalho, erro numa passada nunca pede virada nem finge sucesso,
//! e cancelar entre as passadas deixa claro que só a frente saiu.

use crate::app::ViewerController;
use crate::dialogs::close_on_escape;
use crate::i18n::{tr, trf};
use crate::print_choice::manual_copies_warning;
use crate::printing::{
    ManualDuplexPlan, ManualPassKind, PrintErrorKind, PrintOptions, PrintOutcome, PrintResult,
};
use adw::prelude::*;
use gtk4 as gtk;
use libadwaita as adw;
use std::cell::Cell;
use std::rc::Rc;
use std::sync::mpsc;
use std::thread;

/// O que o controlador espera de um trabalho enviado, para tratar
/// o resultado certo quando ele voltar.
pub(crate) enum PrintExpectation {
    /// Impressão comum numa passada só.
    Normal,
    /// Salvar como PDF: se o destino já existir, perguntar antes
    /// de sobrescrever e reenviar com a confirmação.
    File { options: PrintOptions },
    /// Frente do frente e verso manual: ao terminar, guiar a
    /// virada da pilha (ou confirmar, se era uma folha só).
    ManualFront {
        base_options: PrintOptions,
        plan: ManualDuplexPlan,
    },
    /// Verso do frente e verso manual: ao terminar, confirmar.
    ManualBack {
        base_options: PrintOptions,
        plan: ManualDuplexPlan,
    },
}

impl ViewerController {
    /// Trata um resultado vindo do serviço de impressão, conforme
    /// o trabalho que o originou. Chamado pelo laço de poll.
    pub(crate) fn handle_print_result(&self, result: PrintResult) {
        let expectation = self
            .runtime
            .print_expectations
            .borrow_mut()
            .pop_front()
            .unwrap_or(PrintExpectation::Normal);
        let Some(controller) = self.runtime.weak_self.borrow().upgrade() else {
            self.finish_print_job();
            return;
        };
        match expectation {
            PrintExpectation::Normal => controller.handle_normal_result(result),
            PrintExpectation::File { options } => controller.handle_file_result(options, result),
            PrintExpectation::ManualFront { base_options, plan } => {
                controller.handle_manual_front_result(base_options, plan, result)
            }
            PrintExpectation::ManualBack { base_options, plan } => {
                controller.handle_manual_back_result(base_options, plan, result)
            }
        }
    }

    /// O serviço de impressão morreu: nenhum resultado mais volta.
    pub(crate) fn handle_print_disconnected(&self) {
        self.runtime.print_expectations.borrow_mut().clear();
        self.finish_print_job();
        self.show_error_dialog(
            &tr("Printing failed"),
            &tr("The printing service was interrupted. Restart the application to try again. If a manual two-sided job was in progress, check the stack at the printer: the pass that had already been sent may have printed."),
        );
        self.show_status(&tr("Printing failed: service interrupted."));
    }

    fn handle_normal_result(self: &Rc<Self>, result: PrintResult) {
        self.finish_print_job();
        match result {
            Ok(outcome) => {
                self.show_status(&outcome.message);
                self.show_sent_toast(&outcome);
            }
            Err(failure) if failure.kind == PrintErrorKind::Cancelled => {
                self.show_toast(&failure.message);
                self.show_status(&failure.message);
            }
            Err(failure) => {
                self.show_failure_dialog(
                    &tr("Printing failed"),
                    &trf(
                        "Could not print: {error}",
                        &[("error", failure.message.clone())],
                    ),
                    &failure,
                );
                self.show_status(&trf(
                    "Printing failed: {error}",
                    &[("error", failure.message.clone())],
                ));
            }
        }
    }

    fn handle_file_result(self: &Rc<Self>, options: PrintOptions, result: PrintResult) {
        self.finish_print_job();
        match result {
            Ok(outcome) => {
                self.show_toast(&outcome.message);
                self.show_status(&outcome.message);
            }
            Err(failure) if failure.kind == PrintErrorKind::DestinationExists => {
                self.ask_overwrite_existing(options);
            }
            Err(failure) if failure.kind == PrintErrorKind::Cancelled => {
                self.show_toast(&tr(
                    "Save as PDF cancelled; the destination file was not changed.",
                ));
                self.show_status(&tr("Save as PDF cancelled."));
            }
            Err(failure) => {
                self.show_error_dialog(
                    &tr("Failed to save as PDF"),
                    &trf(
                        "Could not save: {error}",
                        &[("error", failure.message.clone())],
                    ),
                );
                self.show_status(&trf(
                    "Failed to save as PDF: {error}",
                    &[("error", failure.message.clone())],
                ));
            }
        }
    }

    fn handle_manual_front_result(
        self: &Rc<Self>,
        base_options: PrintOptions,
        plan: ManualDuplexPlan,
        result: PrintResult,
    ) {
        match result {
            Ok(outcome) => {
                debug_assert_eq!(outcome.manual_pass, Some(ManualPassKind::Front));
                if plan.needs_flip() {
                    // O trabalho não terminou: falta virar a pilha e
                    // imprimir o verso. O botão continua sendo o de
                    // cancelar e a janela de virada guia o resto.
                    self.set_render_spinner(false);
                    self.show_status(&tr(
                        "Front sent. Flip the stack and confirm to print the back.",
                    ));
                    self.show_flip_dialog(base_options, plan, outcome, None);
                } else {
                    self.finish_print_job();
                    self.show_status(&outcome.message);
                    self.show_manual_done_dialog(
                        &tr("It is a single sheet, with no back to flip."),
                        &outcome,
                    );
                }
            }
            Err(failure) => {
                // Erro na frente: nada de pedir virada nem fingir
                // sucesso. A pilha pode ter saído pela metade.
                self.finish_print_job();
                let heading = if failure.kind == PrintErrorKind::Cancelled {
                    tr("Manual two-sided printing interrupted")
                } else {
                    tr("Failure in the front of the manual two-sided job")
                };
                self.show_failure_dialog(
                    &heading,
                    &trf("{error}\n\nThe back was not sent and no flipping is needed. Check the stack at the printer before trying again, so sheets that have already come out are not duplicated.", &[("error", failure.message.clone())]),
                    &failure,
                );
                self.show_status(&trf(
                    "Printing failed: {error}",
                    &[("error", failure.message.clone())],
                ));
            }
        }
    }

    fn handle_manual_back_result(
        self: &Rc<Self>,
        base_options: PrintOptions,
        plan: ManualDuplexPlan,
        result: PrintResult,
    ) {
        self.finish_print_job();
        match result {
            Ok(outcome) => {
                debug_assert_eq!(outcome.manual_pass, Some(ManualPassKind::Back));
                self.show_status(&outcome.message);
                self.show_manual_done_dialog(
                    &tr("Manual two-sided printing finished: both passes were sent."),
                    &outcome,
                );
            }
            Err(failure) => {
                // A frente já saiu; o verso falhou. Oferecer tentar
                // o verso de novo (a pilha continua virada), sem
                // reimprimir a frente.
                let heading = if failure.kind == PrintErrorKind::Cancelled {
                    tr("Back cancelled")
                } else {
                    tr("Failure in the back of the manual two-sided job")
                };
                let dialog = adw::AlertDialog::builder()
                    .heading(&heading)
                    .body(trf("{error}\n\nThe front has already printed and the stack is still flipped in the tray. You can try printing the back again, without reprinting the front.", &[("error", failure.message.clone())]))
                    .build();
                dialog.add_response("close", &tr("Close"));
                dialog.add_response("retry", &tr("Try printing the back again"));
                dialog.set_response_appearance("retry", adw::ResponseAppearance::Suggested);
                dialog.set_default_response(Some("close"));
                dialog.set_close_response("close");
                let controller = self.clone();
                dialog.connect_response(None, move |_, response| {
                    if response == "retry" {
                        controller.submit_manual_pass_or_reopen_flip(
                            base_options.clone(),
                            plan.clone(),
                            ManualPassKind::Back,
                        );
                    }
                });
                dialog.present(Some(&self.chrome.window));
                self.show_status(&trf(
                    "Printing failed: {error}",
                    &[("error", failure.message.clone())],
                ));
            }
        }
    }

    /// Erro persistente em diálogo. Se a falha carrega um trabalho
    /// que pode ter entrado na fila do CUPS, oferece cancelá-lo.
    fn show_failure_dialog(
        self: &Rc<Self>,
        heading: &str,
        body: &str,
        failure: &crate::printing::PrintFailure,
    ) {
        let dialog = adw::AlertDialog::builder()
            .heading(heading)
            .body(body)
            .build();
        if let Some(job_id) = &failure.cups_job_id {
            dialog.add_response("cancel-job", &tr("Cancel in the queue"));
            let controller = self.clone();
            let job_id = job_id.clone();
            dialog.connect_response(Some("cancel-job"), move |_, _| {
                controller.cancel_cups_job_in_background(job_id.clone());
            });
        }
        dialog.add_response("ok", &tr("Got it"));
        dialog.set_default_response(Some("ok"));
        dialog.set_close_response("ok");
        dialog.present(Some(&self.chrome.window));
    }

    /// Confirmação de término do frente e verso manual, com a
    /// mensagem honesta do núcleo (na fila de qual impressora,
    /// trabalho qual, enviado ≠ impresso) e, havendo trabalho na
    /// fila do CUPS, a chance de cancelá-lo de verdade.
    fn show_manual_done_dialog(self: &Rc<Self>, heading: &str, outcome: &PrintOutcome) {
        let path_note = match outcome.path {
            crate::printing::PrintPathKind::RenderedThenCups => {
                tr("\n\nThe sheets were composed here before sending, as the preview showed.")
            }
            crate::printing::PrintPathKind::DirectToCups => {
                tr("\n\nThe PDF was sent directly, without rendering.")
            }
            _ => String::new(),
        };
        let dialog = adw::AlertDialog::builder()
            .heading(tr("Manual two-sided printing"))
            .body(trf(
                "{heading}\n\n{message}{path_note}",
                &[
                    ("heading", heading.to_string()),
                    ("message", outcome.message.clone()),
                    ("path_note", path_note),
                ],
            ))
            .build();
        if let Some(job_id) = &outcome.cups_job_id {
            dialog.add_response("cancel-job", &tr("Cancel in the queue"));
            let controller = self.clone();
            let job_id = job_id.clone();
            dialog.connect_response(Some("cancel-job"), move |_, _| {
                controller.cancel_cups_job_in_background(job_id.clone());
            });
        }
        dialog.add_response("ok", &tr("Got it"));
        dialog.set_default_response(Some("ok"));
        dialog.set_close_response("ok");
        dialog.present(Some(&self.chrome.window));
    }

    /// Toast de "enviado" com botão para cancelar o trabalho na
    /// fila do CUPS pelo identificador, enquanto ele ainda está lá.
    fn show_sent_toast(self: &Rc<Self>, outcome: &PrintOutcome) {
        let toast = adw::Toast::new(&outcome.message);
        if let Some(job_id) = &outcome.cups_job_id {
            toast.set_button_label(Some(&tr("Cancel in the queue")));
            toast.set_timeout(10);
            let controller = self.clone();
            let job_id = job_id.clone();
            toast.connect_button_clicked(move |_| {
                controller.cancel_cups_job_in_background(job_id.clone());
            });
        }
        self.chrome.toast_overlay.add_toast(toast);
    }

    /// Cancela um trabalho já entregue ao CUPS fora da thread da
    /// interface e mostra o resultado em português.
    fn cancel_cups_job_in_background(self: &Rc<Self>, job_id: String) {
        // O serviço vive em Rc e não pode ir para outra thread; o
        // backend clonado pode, e é ele que sabe cancelar.
        let backend = self.services.printer.backend().clone();
        let job_id_for_thread = job_id.clone();
        let (sender, receiver) = mpsc::channel::<Result<String, String>>();
        let receiver = std::cell::RefCell::new(receiver);
        let weak = Rc::downgrade(self);
        let job_id_for_handler = job_id.clone();
        // Resposta por evento, sem timer de espera.
        let token =
            crate::ui_dispatch::register(Rc::new(move || match receiver.borrow().try_recv() {
                Ok(Ok(message)) => {
                    if let Some(controller) = weak.upgrade() {
                        controller
                            .services
                            .printer
                            .forget_cups_job(&job_id_for_handler);
                        controller.show_toast(&message);
                        controller.show_status(&message);
                    }
                    false
                }
                Ok(Err(error)) => {
                    if let Some(controller) = weak.upgrade() {
                        controller.show_error_dialog(&tr("Cancel printing"), &error);
                        controller.show_status(&error);
                    }
                    false
                }
                Err(mpsc::TryRecvError::Empty) => true,
                Err(mpsc::TryRecvError::Disconnected) => false,
            }));
        let wake = crate::ui_dispatch::wake_fn(token);
        let spawned = thread::Builder::new()
            .name("bigpdfview-cancel-cups-job".into())
            .spawn(move || {
                let _ = sender.send(crate::printing::cancel_cups_job_with_backend(
                    &backend,
                    &job_id_for_thread,
                ));
                wake();
            });
        if spawned.is_err() {
            crate::ui_dispatch::unregister(token);
            self.show_error_dialog(
                &tr("Cancel printing"),
                &tr("Could not start cancelling the job in the queue."),
            );
            return;
        }
        self.show_status(&tr("Cancelling the job in the printer queue…"));
    }

    /// Pergunta antes de sobrescrever o PDF que já existe.
    /// Cancelar mantém o arquivo antigo intacto.
    fn ask_overwrite_existing(self: &Rc<Self>, options: PrintOptions) {
        let destination = options.print_to_file.clone().unwrap_or_default();
        let file_name = destination
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| destination.display().to_string());
        let dialog = adw::AlertDialog::builder()
            .heading(tr("Replace the file?"))
            .body(trf("A file named “{file_name}” already exists:\n{path}\n\nReplacing it deletes its current contents. If you prefer, keep the current file and save with another name.", &[("file_name", file_name.clone()), ("path", destination.display().to_string())]))
            .build();
        dialog.add_response("keep", &tr("Keep the current file"));
        dialog.add_response("replace", &tr("Replace"));
        dialog.set_response_appearance("replace", adw::ResponseAppearance::Destructive);
        dialog.set_default_response(Some("keep"));
        dialog.set_close_response("keep");
        let controller = self.clone();
        dialog.connect_response(None, move |_, response| {
            if response == "replace" {
                let mut confirmed = options.clone();
                confirmed.overwrite_existing = true;
                if let Err(error) = controller.submit_print_job(
                    confirmed.clone(),
                    PrintExpectation::File { options: confirmed },
                ) {
                    controller.show_error_dialog(
                        &tr("Failed to save as PDF"),
                        &trf("Could not save: {error}", &[("error", error)]),
                    );
                }
            } else {
                controller.show_toast(&trf(
                    "File kept, not replaced: {file_name}.",
                    &[("file_name", file_name.clone())],
                ));
                controller.show_status(&tr("Save as PDF cancelled; current file kept."));
            }
        });
        dialog.present(Some(&self.chrome.window));
    }

    /// Envia uma passada do manual e devolve o erro imediato, se
    /// o envio nem entrar na fila (quem chama decide se o diálogo
    /// continua aberto ou se a janela de virada reabre).
    pub(crate) fn submit_manual_pass(
        self: &Rc<Self>,
        base_options: &PrintOptions,
        plan: &ManualDuplexPlan,
        pass: ManualPassKind,
    ) -> Result<(), String> {
        let mut options = base_options.clone();
        options.manual_duplex_pass = Some(pass);
        options.duplex = crate::printing::Duplex::OneSided;
        let expectation = match pass {
            ManualPassKind::Front => PrintExpectation::ManualFront {
                base_options: base_options.clone(),
                plan: plan.clone(),
            },
            ManualPassKind::Back => PrintExpectation::ManualBack {
                base_options: base_options.clone(),
                plan: plan.clone(),
            },
        };
        self.submit_print_job(options, expectation)
    }

    /// Envia uma passada do manual; se o envio nem entrar na fila,
    /// reabre a janela de virada com o erro (a pilha continua
    /// virada e nada foi enviado), em vez de perder o fluxo.
    pub(crate) fn submit_manual_pass_or_reopen_flip(
        self: &Rc<Self>,
        base_options: PrintOptions,
        plan: ManualDuplexPlan,
        pass: ManualPassKind,
    ) {
        if let Err(error) = self.submit_manual_pass(&base_options, &plan, pass) {
            if pass == ManualPassKind::Back {
                let outcome = PrintOutcome {
                    message: String::new(),
                    cups_job_id: None,
                    printer: base_options.printer.clone(),
                    manual_pass: Some(ManualPassKind::Front),
                    path: crate::printing::PrintPathKind::DirectToCups,
                };
                self.show_flip_dialog(
                    base_options,
                    plan,
                    outcome,
                    Some(trf("The back was not sent: {error} The stack is still flipped; try again when you are ready.", &[("error", error)])),
                );
            } else {
                self.show_error_dialog(
                    &tr("Printing failed"),
                    &trf("Could not send the front: {error}", &[("error", error)]),
                );
            }
        }
    }

    /// Janela que guia a virada da pilha entre as passadas.
    /// Esc, fechar a janela ou o botão de cancelar significam a
    /// mesma coisa: só a frente foi enviada, o verso não sai.
    fn show_flip_dialog(
        self: &Rc<Self>,
        base_options: PrintOptions,
        plan: ManualDuplexPlan,
        front_outcome: PrintOutcome,
        note: Option<String>,
    ) {
        let dialog = gtk::Window::new();
        dialog.set_transient_for(Some(&self.chrome.window));
        dialog.set_modal(true);
        dialog.set_title(Some(&tr("Manual two-sided printing")));
        dialog.set_default_size(520, 0);
        dialog.set_resizable(false);
        close_on_escape(&dialog);

        let content = gtk::Box::new(gtk::Orientation::Vertical, 10);
        content.set_margin_top(16);
        content.set_margin_bottom(16);
        content.set_margin_start(16);
        content.set_margin_end(16);

        let heading = gtk::Label::new(Some(&tr("Flip the stack to print the back")));
        heading.add_css_class("title-2");
        heading.set_xalign(0.0);
        heading.set_wrap(true);
        content.append(&heading);

        let front_sheets = plan
            .pass(ManualPassKind::Front)
            .map(|pass| pass.sheet_count())
            .unwrap_or(0);
        let back_sheets = plan
            .pass(ManualPassKind::Back)
            .map(|pass| pass.sheet_count())
            .unwrap_or(0);
        let printer = front_outcome
            .printer
            .clone()
            .or_else(|| base_options.printer.clone());
        let job = front_outcome
            .cups_job_id
            .as_ref()
            .map(|job_id| trf(" (job {job_id})", &[("job_id", job_id.clone())]))
            .unwrap_or_default();
        let copies_text = if plan.copies > 1 {
            trf(", {copies} copies", &[("copies", plan.copies.to_string())])
        } else {
            String::new()
        };
        let mut body = match &printer {
            Some(printer) => trf("The front was sent to printer {printer}{job}: {front_sheets} sheet(s) per copy{copies_text}. Wait for the printer to finish printing the front before flipping it.", &[("printer", printer.clone()), ("job", job.clone()), ("front_sheets", front_sheets.to_string()), ("copies_text", copies_text.clone())]),
            None => trf("The front was sent to the default printer{job}: {front_sheets} sheet(s) per copy{copies_text}. Wait for the printer to finish printing the front before flipping it.", &[("job", job.clone()), ("front_sheets", front_sheets.to_string()), ("copies_text", copies_text.clone())]),
        };
        body.push_str(&trf("\n\n1. Take the whole stack that came out, without shuffling it and without changing the order of the sheets.\n2. Flip the whole stack at once (not sheet by sheet) and put it back in the input tray, with the blank side facing where your printer prints.\n3. Tap “I flipped it, print the back”: the back ({back_sheets} sheet(s) per copy) comes out in reverse order, to line up with the flipped stack.", &[("back_sheets", back_sheets.to_string())]));
        if plan.composed_sheets_per_copy % 2 == 1 {
            body.push_str(&tr("\n\nThe total is odd: the last sheet keeps only the front, with no back, as it should be."));
        }
        if let Some(warning) = manual_copies_warning(plan.copies, front_sheets) {
            body.push_str(&trf("\n\n{warning}", &[("warning", warning)]));
        }
        body.push_str(&tr("\n\nThe exact direction of the flip (by the side, like a book, or by the top, like a pad) depends on how your printer delivers and pulls the paper. Check the first finished sheet: if the back comes out upside down, flip the stack the other way next time."));
        if let Some(note) = &note {
            body.push_str(&trf("\n\n{note}", &[("note", note.clone())]));
        }
        let body_label = gtk::Label::new(Some(&body));
        body_label.set_xalign(0.0);
        body_label.set_wrap(true);
        body_label.set_max_width_chars(58);
        content.append(&body_label);

        let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        actions.set_halign(gtk::Align::End);
        actions.set_margin_top(6);
        let cancel_button = gtk::Button::with_label(&tr("Cancel (only the front was sent)"));
        let back_button = gtk::Button::with_label(&tr("I flipped it, print the back"));
        back_button.add_css_class("suggested-action");
        actions.append(&cancel_button);
        actions.append(&back_button);
        content.append(&actions);
        dialog.set_child(Some(&content));

        // `decided` separa o fechamento pelo botão do verso do
        // cancelamento (Esc, fechar a janela, botão de cancelar).
        let decided = Rc::new(Cell::new(false));
        {
            let dialog = dialog.clone();
            cancel_button.connect_clicked(move |_| dialog.close());
        }
        {
            let decided = decided.clone();
            let dialog = dialog.clone();
            let controller = self.clone();
            back_button.connect_clicked(move |_| {
                decided.set(true);
                dialog.close();
                controller.submit_manual_pass_or_reopen_flip(
                    base_options.clone(),
                    plan.clone(),
                    ManualPassKind::Back,
                );
            });
        }
        {
            let controller = self.clone();
            dialog.connect_close_request(move |_| {
                if !decided.get() {
                    controller.finish_print_job();
                    controller.show_status(&tr("Manual two-sided printing cancelled between passes: only the front was sent, the back was not printed."));
                    let info = adw::AlertDialog::builder()
                        .heading(tr("Back not printed"))
                        .body(tr("You cancelled between passes: only the front was sent to the printer and the back was not printed. The stack keeps only the front."))
                        .build();
                    info.add_response("ok", &tr("Got it"));
                    info.set_default_response(Some("ok"));
                    info.set_close_response("ok");
                    info.present(Some(&controller.chrome.window));
                }
                gtk::glib::Propagation::Proceed
            });
        }
        dialog.present();
        back_button.grab_focus();
    }
}
