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
        if let Some(progress) = self.progress() {
            progress.fail(
                &tr("Printing failed"),
                &tr("Printing stopped. Restart the program and try again. If you were printing front and back by hand, check the stack at the printer: the side already sent may have printed."),
            );
            self.show_status(&tr("Printing failed."));
            return;
        }
        self.show_error_dialog(
            &tr("Printing failed"),
            &tr("Printing stopped. Restart the program and try again. If you were printing front and back by hand, check the stack at the printer: the side already sent may have printed."),
        );
        self.show_status(&tr("Printing failed."));
    }

    /// Progresso aberto pelo diálogo de opções, se houver.
    fn progress(&self) -> Option<Rc<crate::print_progress::PrintProgress>> {
        self.runtime.print_progress.borrow().clone()
    }

    /// Acompanha o trabalho enviado até sair da fila e chama
    /// `on_final` com o retrato final (`None` = não deu para
    /// acompanhar; quem chama mostra o enviado sem fingir).
    fn track_outcome(
        self: &Rc<Self>,
        progress: Rc<crate::print_progress::PrintProgress>,
        outcome: &PrintOutcome,
        pass_label: Option<String>,
        on_final: impl Fn(Option<crate::print_tracking::TrackedJob>) + 'static,
    ) {
        match &outcome.cups_job_id {
            Some(job_id) => progress.begin_tracking(
                self.services.printer.backend().clone(),
                outcome.printer.clone(),
                job_id.clone(),
                pass_label,
                on_final,
            ),
            None => on_final(None),
        }
    }

    /// Fim acompanhado de uma impressão comum (ou do verso):
    /// terminou, cancelou, parou por erro ou saiu da fila.
    fn finish_tracked(
        self: &Rc<Self>,
        progress: &Rc<crate::print_progress::PrintProgress>,
        tracked: Option<crate::print_tracking::TrackedJob>,
        sent_message: &str,
        done_heading: &str,
    ) {
        use crate::print_tracking::TrackedState;
        match tracked.as_ref().map(|job| job.state) {
            Some(TrackedState::Completed) => {
                progress.finish(
                    done_heading,
                    &tr("The printer reported it finished. Check the sheets that came out."),
                    true,
                );
                self.show_status(done_heading);
            }
            Some(TrackedState::Cancelled) => {
                progress.finish(
                    &tr("Printing cancelled"),
                    &tr("This printing was cancelled. Sheets that already came out stay printed."),
                    false,
                );
                self.show_status(&tr("Printing cancelled."));
            }
            Some(TrackedState::Aborted) => {
                progress.fail(
                    &tr("Printing stopped at the printer"),
                    &tr("The printer stopped this printing. Check the printer, then try again."),
                );
                self.show_status(&tr("Printing failed."));
            }
            Some(TrackedState::Gone) if progress.is_cancelling() => {
                progress.finish(
                    &tr("Printing cancelled"),
                    &tr("This printing was cancelled. Sheets that already came out stay printed."),
                    false,
                );
                self.show_status(&tr("Printing cancelled."));
            }
            Some(TrackedState::Gone) => {
                progress.finish(
                    &tr("Finished"),
                    &tr("It left the printer line. The printer did not keep a record of how it ended; check the sheets that came out."),
                    true,
                );
                self.show_status(&tr("Finished"));
            }
            _ => {
                // Sem acompanhamento: o enviado, dito como enviado.
                progress.finish(&tr("Sent to the printer"), sent_message, true);
                self.show_status(sent_message);
            }
        }
    }

    fn handle_normal_result(self: &Rc<Self>, result: PrintResult) {
        self.finish_print_job();
        match result {
            Ok(outcome) => {
                self.show_status(&outcome.message);
                match self.progress() {
                    Some(progress) => {
                        let controller = self.clone();
                        let message = outcome.message.clone();
                        self.track_outcome(progress.clone(), &outcome, None, move |tracked| {
                            controller.finish_tracked(
                                &progress,
                                tracked,
                                &message,
                                &tr("Finished printing"),
                            );
                        });
                    }
                    None => self.show_sent_toast(&outcome),
                }
            }
            Err(failure) if failure.kind == PrintErrorKind::Cancelled => {
                if let Some(progress) = self.progress() {
                    progress.finish(&tr("Printing cancelled"), &failure.message, false);
                } else {
                    self.show_toast(&failure.message);
                }
                self.show_status(&failure.message);
            }
            Err(failure) => {
                if let Some(progress) = self.progress() {
                    progress.fail(&tr("Printing failed"), &failure.message);
                } else {
                    self.show_failure_dialog(
                        &tr("Printing failed"),
                        &trf(
                            "Could not print: {error}",
                            &[("error", failure.message.clone())],
                        ),
                        &failure,
                    );
                }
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
                if let Some(progress) = self.progress() {
                    progress.finish(&tr("PDF saved"), &outcome.message, true);
                } else {
                    self.show_toast(&outcome.message);
                }
                self.show_status(&outcome.message);
            }
            Err(failure) if failure.kind == PrintErrorKind::DestinationExists => {
                self.ask_overwrite_existing(options);
            }
            Err(failure) if failure.kind == PrintErrorKind::Cancelled => {
                if let Some(progress) = self.progress() {
                    progress.finish(
                        &tr("Save as PDF cancelled"),
                        &tr("Save as PDF cancelled; the chosen file was not changed."),
                        false,
                    );
                } else {
                    self.show_toast(&tr(
                        "Save as PDF cancelled; the chosen file was not changed.",
                    ));
                }
                self.show_status(&tr("Save as PDF cancelled."));
            }
            Err(failure) => {
                if let Some(progress) = self.progress() {
                    progress.fail(&tr("Failed to save as PDF"), &failure.message);
                } else {
                    self.show_error_dialog(
                        &tr("Failed to save as PDF"),
                        &trf(
                            "Could not save: {error}",
                            &[("error", failure.message.clone())],
                        ),
                    );
                }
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
                self.set_render_spinner(false);
                match self.progress() {
                    Some(progress) => {
                        progress.set_manual(true);
                        if let Some(pass) = plan.pass(ManualPassKind::Front) {
                            progress.set_total_pages(Some(
                                pass.sheet_count().saturating_mul(plan.copies),
                            ));
                        }
                        let controller = self.clone();
                        let message = outcome.message.clone();
                        let outcome_for_flip = outcome.clone();
                        self.track_outcome(
                            progress.clone(),
                            &outcome,
                            Some(tr("Front")),
                            move |tracked| {
                                controller.front_tracked(
                                    &progress,
                                    base_options.clone(),
                                    plan.clone(),
                                    &outcome_for_flip,
                                    tracked,
                                    &message,
                                );
                            },
                        );
                    }
                    None if plan.needs_flip() => {
                        self.show_status(&tr(
                            "Front sent. Flip the stack and confirm to print the back.",
                        ));
                        self.show_flip_dialog(base_options, plan, outcome, None);
                    }
                    None => {
                        self.finish_print_job();
                        self.show_status(&outcome.message);
                        self.show_manual_done_dialog(
                            &tr("It is a single sheet, with no back to flip."),
                            &outcome,
                        );
                    }
                }
            }
            Err(failure) => {
                // Erro na frente: nada de pedir virada nem fingir
                // sucesso. A pilha pode ter saído pela metade.
                self.finish_print_job();
                let heading = if failure.kind == PrintErrorKind::Cancelled {
                    tr("Manual two-sided printing interrupted")
                } else {
                    tr("The front did not print")
                };
                let body = trf("{error}\n\nThe back was not sent and no flipping is needed. Check the stack at the printer before trying again, so sheets that have already come out are not duplicated.", &[("error", failure.message.clone())]);
                if let Some(progress) = self.progress() {
                    if failure.kind == PrintErrorKind::Cancelled {
                        progress.finish(&heading, &body, false);
                    } else {
                        progress.fail(&heading, &body);
                    }
                } else {
                    self.show_failure_dialog(&heading, &body, &failure);
                }
                self.show_status(&trf(
                    "Printing failed: {error}",
                    &[("error", failure.message.clone())],
                ));
            }
        }
    }

    /// Frente acompanhada até sair da fila: só então pede a
    /// virada (ou fecha, se era folha única). Cancelada ou
    /// parada, nada de virada.
    fn front_tracked(
        self: &Rc<Self>,
        progress: &Rc<crate::print_progress::PrintProgress>,
        base_options: PrintOptions,
        plan: ManualDuplexPlan,
        outcome: &PrintOutcome,
        tracked: Option<crate::print_tracking::TrackedJob>,
        sent_message: &str,
    ) {
        use crate::print_tracking::TrackedState;
        match tracked.as_ref().map(|job| job.state) {
            Some(TrackedState::Cancelled) => {
                self.finish_print_job();
                progress.finish(
                    &tr("Printing cancelled"),
                    &tr("The front was cancelled and the back was not sent. Sheets that already came out stay printed."),
                    false,
                );
                self.show_status(&tr("Printing cancelled."));
                return;
            }
            Some(TrackedState::Aborted) => {
                self.finish_print_job();
                progress.fail(
                    &tr("The front did not print"),
                    &tr("The printer stopped the front. Check the stack at the printer before trying again, so sheets that have already come out are not duplicated."),
                );
                self.show_status(&tr("Printing failed."));
                return;
            }
            Some(TrackedState::Gone) if progress.is_cancelling() => {
                self.finish_print_job();
                progress.finish(
                    &tr("Printing cancelled"),
                    &tr("The front was cancelled and the back was not sent. Sheets that already came out stay printed."),
                    false,
                );
                self.show_status(&tr("Printing cancelled."));
                return;
            }
            _ => {}
        }
        if !plan.needs_flip() {
            self.finish_print_job();
            self.finish_tracked(progress, tracked, sent_message, &tr("Finished printing"));
            return;
        }
        self.show_status(&tr(
            "Front sent. Flip the stack and confirm to print the back.",
        ));
        let note = if tracked.is_none() {
            Some(tr(
                "Wait for the printer to finish printing the front before flipping it.",
            ))
        } else {
            None
        };
        self.ask_flip_in_progress(progress, base_options, plan, outcome, note);
    }

    /// Etapa Vire a pilha dentro do progresso, botão Já virei.
    fn ask_flip_in_progress(
        self: &Rc<Self>,
        progress: &Rc<crate::print_progress::PrintProgress>,
        base_options: PrintOptions,
        plan: ManualDuplexPlan,
        front_outcome: &PrintOutcome,
        note: Option<String>,
    ) {
        let body = flip_body(&plan, &base_options, front_outcome, note.as_deref());
        let controller = self.clone();
        let progress_cancel = progress.clone();
        let controller_cancel = self.clone();
        progress.ask_flip(
            &body,
            move || {
                controller.submit_manual_pass_or_reopen_flip(
                    base_options.clone(),
                    plan.clone(),
                    ManualPassKind::Back,
                );
            },
            move || {
                controller_cancel.finish_print_job();
                controller_cancel.show_status(&tr("Manual two-sided printing cancelled in the middle: only the front was sent, the back was not printed."));
                progress_cancel.finish(
                    &tr("Back not printed"),
                    &tr("You cancelled in the middle: only the front was sent to the printer and the back was not printed. The stack keeps only the front."),
                    false,
                );
            },
        );
    }

    fn handle_manual_back_result(
        self: &Rc<Self>,
        base_options: PrintOptions,
        plan: ManualDuplexPlan,
        result: PrintResult,
    ) {
        match result {
            Ok(outcome) => {
                debug_assert_eq!(outcome.manual_pass, Some(ManualPassKind::Back));
                self.show_status(&outcome.message);
                match self.progress() {
                    Some(progress) => {
                        if let Some(pass) = plan.pass(ManualPassKind::Back) {
                            progress.set_total_pages(Some(
                                pass.sheet_count().saturating_mul(plan.copies),
                            ));
                        }
                        let controller = self.clone();
                        let message = outcome.message.clone();
                        self.track_outcome(
                            progress.clone(),
                            &outcome,
                            Some(tr("Back")),
                            move |tracked| {
                                controller.finish_print_job();
                                controller.finish_tracked(
                                    &progress,
                                    tracked,
                                    &message,
                                    &tr("Finished: front and back printed"),
                                );
                            },
                        );
                    }
                    None => {
                        self.finish_print_job();
                        self.show_manual_done_dialog(
                            &tr("Manual two-sided printing finished: front and back were sent."),
                            &outcome,
                        );
                    }
                }
            }
            Err(failure) => {
                // A frente já saiu; o verso falhou. Oferecer tentar
                // o verso de novo (a pilha continua virada), sem
                // reimprimir a frente.
                self.finish_print_job();
                let heading = if failure.kind == PrintErrorKind::Cancelled {
                    tr("Back cancelled")
                } else {
                    tr("The back did not print")
                };
                let body = trf("{error}\n\nThe front has already printed and the stack is still flipped in the tray. You can try printing the back again, without reprinting the front.", &[("error", failure.message.clone())]);
                if let Some(progress) = self.progress() {
                    if failure.kind == PrintErrorKind::Cancelled {
                        progress.finish(&heading, &body, false);
                    } else {
                        let controller = self.clone();
                        let progress_close = progress.clone();
                        progress.ask(
                            &heading,
                            &body,
                            &tr("Try printing the back again"),
                            move || {
                                controller.submit_manual_pass_or_reopen_flip(
                                    base_options.clone(),
                                    plan.clone(),
                                    ManualPassKind::Back,
                                );
                            },
                            &tr("Close"),
                            move || progress_close.close_both(),
                        );
                    }
                } else {
                    let dialog = adw::AlertDialog::builder()
                        .heading(&heading)
                        .body(&body)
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
                }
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
            dialog.add_response("cancel-job", &tr("Cancel printing"));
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
                tr("\n\nThe sheets were prepared here before sending, as the preview showed.")
            }
            crate::printing::PrintPathKind::DirectToCups => {
                tr("\n\nThe PDF was sent to the printer as it is.")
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
            dialog.add_response("cancel-job", &tr("Cancel printing"));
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
            toast.set_button_label(Some(&tr("Cancel printing")));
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
    pub(crate) fn cancel_cups_job_in_background(self: &Rc<Self>, job_id: String) {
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
                        if controller.progress().is_none() {
                            controller.show_toast(&message);
                        }
                        controller.show_status(&message);
                    }
                    false
                }
                Ok(Err(error)) => {
                    if let Some(controller) = weak.upgrade() {
                        if let Some(progress) = controller.progress() {
                            progress.cancel_failed(&error);
                        } else {
                            controller.show_error_dialog(&tr("Cancel printing"), &error);
                        }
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
            if let Some(progress) = self.progress() {
                progress.cancel_failed(&tr("Could not start cancelling printing."));
            } else {
                self.show_error_dialog(
                    &tr("Cancel printing"),
                    &tr("Could not start cancelling printing."),
                );
            }
            return;
        }
        self.show_status(&tr("Cancelling printing…"));
    }

    /// Pergunta antes de sobrescrever o PDF que já existe.
    /// Cancelar mantém o arquivo antigo intacto.
    fn ask_overwrite_existing(self: &Rc<Self>, options: PrintOptions) {
        let destination = options.print_to_file.clone().unwrap_or_default();
        let file_name = destination
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| destination.display().to_string());
        if let Some(progress) = self.progress() {
            let body = trf("A file named “{file_name}” already exists:\n{path}\n\nReplacing it deletes its current contents. If you prefer, keep the current file and save with another name.", &[("file_name", file_name.clone()), ("path", destination.display().to_string())]);
            let controller = self.clone();
            let progress_keep = progress.clone();
            let controller_keep = self.clone();
            progress.ask(
                &tr("Replace file?"),
                &body,
                &tr("Replace"),
                move || {
                    let mut confirmed = options.clone();
                    confirmed.overwrite_existing = true;
                    if let Err(error) = controller.submit_print_job(
                        confirmed.clone(),
                        PrintExpectation::File { options: confirmed },
                    ) {
                        if let Some(progress) = controller.progress() {
                            progress.fail(
                                &tr("Failed to save as PDF"),
                                &trf("Could not save: {error}", &[("error", error)]),
                            );
                        }
                    }
                },
                &tr("Keep file"),
                move || {
                    controller_keep.show_status(&tr("Save as PDF cancelled; current file kept."));
                    progress_keep.finish(
                        &tr("File kept"),
                        &trf(
                            "File kept, not replaced: {file_name}.",
                            &[("file_name", file_name.clone())],
                        ),
                        false,
                    );
                },
            );
            return;
        }
        let dialog = adw::AlertDialog::builder()
            .heading(tr("Replace file?"))
            .body(trf("A file named “{file_name}” already exists:\n{path}\n\nReplacing it deletes its current contents. If you prefer, keep the current file and save with another name.", &[("file_name", file_name.clone()), ("path", destination.display().to_string())]))
            .build();
        dialog.add_response("keep", &tr("Keep file"));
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
                if let Some(progress) = self.progress() {
                    let outcome = PrintOutcome {
                        message: String::new(),
                        cups_job_id: None,
                        printer: base_options.printer.clone(),
                        manual_pass: Some(ManualPassKind::Front),
                        path: crate::printing::PrintPathKind::DirectToCups,
                    };
                    self.ask_flip_in_progress(
                        &progress,
                        base_options,
                        plan,
                        &outcome,
                        Some(trf("The back was not sent: {error} The stack is still flipped; try again when you are ready.", &[("error", error)])),
                    );
                    return;
                }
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
            } else if let Some(progress) = self.progress() {
                progress.fail(
                    &tr("Printing failed"),
                    &trf("Could not send the front: {error}", &[("error", error)]),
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

        let body = flip_body(&plan, &base_options, &front_outcome, note.as_deref());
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
                    controller.show_status(&tr("Manual two-sided printing cancelled in the middle: only the front was sent, the back was not printed."));
                    let info = adw::AlertDialog::builder()
                        .heading(tr("Back not printed"))
                        .body(tr("You cancelled in the middle: only the front was sent to the printer and the back was not printed. The stack keeps only the front."))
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

/// Texto que guia a virada da pilha, igual na janela antiga e
/// na etapa Vire a pilha do progresso.
fn flip_body(
    plan: &ManualDuplexPlan,
    base_options: &PrintOptions,
    front_outcome: &PrintOutcome,
    note: Option<&str>,
) -> String {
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
    let copies_text = if plan.copies > 1 {
        trf(", {copies} copies", &[("copies", plan.copies.to_string())])
    } else {
        String::new()
    };
    let mut body = match &printer {
        Some(printer) => trf("The front was sent to printer {printer}: {front_sheets} sheet(s) per copy{copies_text}.", &[("printer", printer.clone()), ("front_sheets", front_sheets.to_string()), ("copies_text", copies_text.clone())]),
        None => trf("The front was sent to the default printer: {front_sheets} sheet(s) per copy{copies_text}.", &[ ("front_sheets", front_sheets.to_string()), ("copies_text", copies_text.clone())]),
    };
    body.push_str(&trf("\n\n1. Take the whole stack that came out, without shuffling it and without changing the order of the sheets.\n2. Flip the whole stack at once (not sheet by sheet) and put it back in the input tray, with the blank side facing where your printer prints.\n3. Tap “I flipped it”: the back ({back_sheets} sheet(s) per copy) comes out in reverse order, to line up with the flipped stack.", &[("back_sheets", back_sheets.to_string())]));
    if plan.composed_sheets_per_copy % 2 == 1 {
        body.push_str(&tr("\n\nThe total is odd: the last sheet keeps only the front, with no back, as it should be."));
    }
    if let Some(warning) = manual_copies_warning(plan.copies, front_sheets) {
        body.push_str(&trf("\n\n{warning}", &[("warning", warning)]));
    }
    body.push_str(&tr("\n\nThe exact direction of the flip (by the side, like a book, or by the top, like a pad) depends on how your printer delivers and pulls the paper. Check the first finished sheet: if the back comes out upside down, flip the stack the other way next time."));
    if let Some(note) = note {
        body.push_str(&trf("\n\n{note}", &[("note", note.to_string())]));
    }
    body
}
