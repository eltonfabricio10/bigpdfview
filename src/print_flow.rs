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
            "Falha na impressão",
            "O serviço de impressão foi interrompido. Reinicie o aplicativo \
             para tentar novamente. Se havia um frente e verso manual em \
             andamento, confira a pilha na impressora: a passada que já \
             tinha sido enviada pode ter impresso.",
        );
        self.show_status("Falha na impressão: serviço interrompido.");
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
                    "Falha na impressão",
                    &format!("Não foi possível imprimir: {}", failure.message),
                    &failure,
                );
                self.show_status(&format!("Falha na impressão: {}", failure.message));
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
                self.show_toast(
                    "Salvar como PDF cancelado; o arquivo de destino não foi alterado.",
                );
                self.show_status("Salvar como PDF cancelado.");
            }
            Err(failure) => {
                self.show_error_dialog(
                    "Falha ao salvar como PDF",
                    &format!("Não foi possível salvar: {}", failure.message),
                );
                self.show_status(&format!("Falha ao salvar como PDF: {}", failure.message));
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
                    self.show_status(
                        "Frente enviada. Vire a pilha e confirme para imprimir o verso.",
                    );
                    self.show_flip_dialog(base_options, plan, outcome, None);
                } else {
                    self.finish_print_job();
                    self.show_status(&outcome.message);
                    self.show_manual_done_dialog("É uma folha só, sem verso para virar.", &outcome);
                }
            }
            Err(failure) => {
                // Erro na frente: nada de pedir virada nem fingir
                // sucesso. A pilha pode ter saído pela metade.
                self.finish_print_job();
                let heading = if failure.kind == PrintErrorKind::Cancelled {
                    "Frente e verso manual interrompido"
                } else {
                    "Falha na frente do frente e verso manual"
                };
                self.show_failure_dialog(
                    heading,
                    &format!(
                        "{}\n\nO verso não foi enviado e nenhuma virada é \
                         necessária. Confira a pilha na impressora antes de \
                         tentar de novo, para não duplicar folhas que já \
                         tenham saído.",
                        failure.message
                    ),
                    &failure,
                );
                self.show_status(&format!("Falha na impressão: {}", failure.message));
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
                    "Frente e verso manual concluído: as duas passadas foram enviadas.",
                    &outcome,
                );
            }
            Err(failure) => {
                // A frente já saiu; o verso falhou. Oferecer tentar
                // o verso de novo (a pilha continua virada), sem
                // reimprimir a frente.
                let heading = if failure.kind == PrintErrorKind::Cancelled {
                    "Verso cancelado"
                } else {
                    "Falha no verso do frente e verso manual"
                };
                let dialog = adw::AlertDialog::builder()
                    .heading(heading)
                    .body(format!(
                        "{}\n\nA frente já foi impressa e a pilha continua \
                         virada na bandeja. Você pode tentar imprimir o \
                         verso de novo, sem reimprimir a frente.",
                        failure.message
                    ))
                    .build();
                dialog.add_response("close", "Fechar");
                dialog.add_response("retry", "Tentar imprimir o verso de novo");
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
                self.show_status(&format!("Falha na impressão: {}", failure.message));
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
            dialog.add_response("cancel-job", "Cancelar na fila");
            let controller = self.clone();
            let job_id = job_id.clone();
            dialog.connect_response(Some("cancel-job"), move |_, _| {
                controller.cancel_cups_job_in_background(job_id.clone());
            });
        }
        dialog.add_response("ok", "Entendi");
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
                "\n\nAs folhas foram compostas aqui antes de enviar, como a prévia mostrou."
            }
            crate::printing::PrintPathKind::DirectToCups => {
                "\n\nO PDF foi enviado direto, sem renderizar."
            }
            _ => "",
        };
        let dialog = adw::AlertDialog::builder()
            .heading("Frente e verso manual")
            .body(format!("{heading}\n\n{}{path_note}", outcome.message))
            .build();
        if let Some(job_id) = &outcome.cups_job_id {
            dialog.add_response("cancel-job", "Cancelar na fila");
            let controller = self.clone();
            let job_id = job_id.clone();
            dialog.connect_response(Some("cancel-job"), move |_, _| {
                controller.cancel_cups_job_in_background(job_id.clone());
            });
        }
        dialog.add_response("ok", "Entendi");
        dialog.set_default_response(Some("ok"));
        dialog.set_close_response("ok");
        dialog.present(Some(&self.chrome.window));
    }

    /// Toast de "enviado" com botão para cancelar o trabalho na
    /// fila do CUPS pelo identificador, enquanto ele ainda está lá.
    fn show_sent_toast(self: &Rc<Self>, outcome: &PrintOutcome) {
        let toast = adw::Toast::new(&outcome.message);
        if let Some(job_id) = &outcome.cups_job_id {
            toast.set_button_label(Some("Cancelar na fila"));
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
                        controller.show_error_dialog("Cancelar impressão", &error);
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
                "Cancelar impressão",
                "Não foi possível iniciar o cancelamento do trabalho na fila.",
            );
            return;
        }
        self.show_status("Cancelando o trabalho na fila da impressora…");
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
            .heading("Substituir o arquivo?")
            .body(format!(
                "Já existe um arquivo chamado “{file_name}”:\n{}\n\n\
                 Substituir apaga o conteúdo atual dele. Se preferir, \
                 mantenha o arquivo atual e salve com outro nome.",
                destination.display()
            ))
            .build();
        dialog.add_response("keep", "Manter o arquivo atual");
        dialog.add_response("replace", "Substituir");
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
                        "Falha ao salvar como PDF",
                        &format!("Não foi possível salvar: {error}"),
                    );
                }
            } else {
                controller.show_toast(&format!("Arquivo mantido, sem substituir: {file_name}."));
                controller.show_status("Salvar como PDF cancelado; arquivo atual mantido.");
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
                    Some(format!(
                        "O verso não foi enviado: {error} A pilha continua \
                         virada; tente de novo quando estiver pronto."
                    )),
                );
            } else {
                self.show_error_dialog(
                    "Falha na impressão",
                    &format!("Não foi possível enviar a frente: {error}"),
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
        dialog.set_title(Some("Frente e verso manual"));
        dialog.set_default_size(520, 0);
        dialog.set_resizable(false);
        close_on_escape(&dialog);

        let content = gtk::Box::new(gtk::Orientation::Vertical, 10);
        content.set_margin_top(16);
        content.set_margin_bottom(16);
        content.set_margin_start(16);
        content.set_margin_end(16);

        let heading = gtk::Label::new(Some("Vire a pilha para imprimir o verso"));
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
            .or_else(|| base_options.printer.clone())
            .unwrap_or_else(|| "padrão".to_string());
        let job = front_outcome
            .cups_job_id
            .as_ref()
            .map(|job_id| format!(" (trabalho {job_id})"))
            .unwrap_or_default();
        let copies_text = if plan.copies > 1 {
            format!(", {} cópias", plan.copies)
        } else {
            String::new()
        };
        let mut body = format!(
            "A frente foi enviada para a impressora {printer}{job}: \
             {front_sheets} folha(s) por cópia{copies_text}. Espere a \
             impressora terminar de imprimir a frente antes de virar.\n\n\
             1. Pegue a pilha inteira que saiu, sem embaralhar e sem mudar \
             a ordem das folhas.\n\
             2. Vire a pilha inteira de uma vez (não folha por folha) e \
             coloque de volta na bandeja de entrada, com o lado em branco \
             voltado para onde a sua impressora imprime.\n\
             3. Toque em “Já virei, imprimir o verso”: o verso ({back_sheets} \
             folha(s) por cópia) sai em ordem reversa, para casar com a \
             pilha virada."
        );
        if plan.composed_sheets_per_copy % 2 == 1 {
            body.push_str(
                "\n\nO total é ímpar: a última folha fica só com a frente, \
                 sem verso, como deve ser.",
            );
        }
        if let Some(warning) = manual_copies_warning(plan.copies, front_sheets) {
            body.push_str(&format!("\n\n{warning}"));
        }
        body.push_str(
            "\n\nO sentido exato da virada (pela lateral, como um livro, ou \
             pelo topo, como um bloco) depende de como a sua impressora \
             entrega e puxa o papel. Confira a primeira folha pronta: se o \
             verso sair de cabeça para baixo, na próxima vez vire a pilha \
             pelo outro sentido.",
        );
        if let Some(note) = &note {
            body.push_str(&format!("\n\n{note}"));
        }
        let body_label = gtk::Label::new(Some(&body));
        body_label.set_xalign(0.0);
        body_label.set_wrap(true);
        body_label.set_max_width_chars(58);
        content.append(&body_label);

        let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        actions.set_halign(gtk::Align::End);
        actions.set_margin_top(6);
        let cancel_button = gtk::Button::with_label("Cancelar (só a frente foi enviada)");
        let back_button = gtk::Button::with_label("Já virei, imprimir o verso");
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
                    controller.show_status(
                        "Frente e verso manual cancelado entre as passadas: \
                         só a frente foi enviada, o verso não foi impresso.",
                    );
                    let info = adw::AlertDialog::builder()
                        .heading("Verso não impresso")
                        .body(
                            "Você cancelou entre as passadas: só a frente foi \
                             enviada para a impressora e o verso não foi \
                             impresso. A pilha fica só com a frente.",
                        )
                        .build();
                    info.add_response("ok", "Entendi");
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
