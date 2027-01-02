//! Ligação do diálogo de impressão: controles entre si, navegação
//! da prévia, escolha de arquivo, descoberta de impressoras,
//! tratador de eventos (descoberta/duplex/tamanhos/prévia) e envio.
//! Nenhuma regra nova aqui: as contas vivem em `print_choice` e a
//! leitura da escolha em `print_dialog`.

// FileChooserNative é o seletor aprovado (depreciado no GTK).
#![allow(deprecated)]

use crate::i18n::{tr, trf};
use crate::print_choice::{
    manual_copies_warning, remembered_from_choice, validate_choice, DialogChoice,
};
use crate::print_dialog::PrintDialog;
use crate::print_flow::PrintExpectation;
use crate::printing::{
    cancel_print_previews, discover_printers_async, print_summary, ManualDuplexPlan,
    ManualPassKind, PrinterDiscoveryResult,
};
use adw::prelude::*;
use gtk4 as gtk;
use libadwaita as adw;
use std::cell::Cell;
use std::rc::Rc;

impl PrintDialog {
    /// Liga os controles entre si (destino, intervalo, cópias,
    /// escala, páginas por folha e os demais avisam a mudança).
    pub(crate) fn wire_controls(self: &Rc<Self>) {
        // Liga os controles entre si. Destino já arquivo na
        // abertura (sem impressora): aba de opções nasce fora.
        self.sync_printer_tab(
            self.controls
                .destination
                .destination_combo
                .active_id()
                .as_deref()
                == Some("file"),
        );
        {
            let this = self.clone();
            self.controls
                .destination
                .destination_combo
                .connect_changed(move |combo| this.on_destination_changed(combo));
        }
        {
            // Registro permanente da impressora escolhida.
            let this = self.clone();
            self.controls
                .printer_options
                .history_button
                .connect_clicked(move |_| {
                    let printer = this
                        .controls
                        .destination
                        .destination_combo
                        .active_id()
                        .and_then(|id| id.strip_prefix("printer:").map(str::to_string));
                    if let Some(printer) = printer {
                        crate::print_history_dialog::show_print_history(
                            &this.shell.dialog,
                            this.backend.clone(),
                            printer,
                        );
                    }
                });
        }
        {
            // Tracejado da área: camada por cima da prévia
            // pronta, resolvida da sonda guardada — clicar só
            // redesenha, sem renderizar a folha de novo nem
            // esperar sonda. Não é escolha de impressão, então
            // não marca os controles como mexidos (a memória
            // da fila que ainda vai chegar continua valendo).
            let this = self.clone();
            self.shell
                .show_printable_area_check
                .connect_toggled(move |_| {
                    this.refresh_summary();
                });
        }
        {
            let this = self.clone();
            self.controls
                .pages
                .range_combo
                .connect_changed(move |combo| {
                    let custom = combo.active_id().as_deref() == Some("range");
                    this.controls.pages.from_label.set_visible(custom);
                    this.controls.pages.from_spin.set_visible(custom);
                    this.controls.pages.from_spin.set_sensitive(custom);
                    this.controls.pages.to_label.set_visible(custom);
                    this.controls.pages.to_spin.set_visible(custom);
                    this.controls.pages.to_spin.set_sensitive(custom);
                    this.user_changed();
                });
        }
        {
            let this = self.clone();
            self.controls
                .pages
                .copies_spin
                .connect_value_changed(move |spin| {
                    this.controls
                        .pages
                        .collate_check
                        .set_sensitive(spin.value_as_int() > 1);
                    this.user_changed();
                });
        }
        {
            let this = self.clone();
            self.controls
                .pages
                .scale_combo
                .connect_changed(move |combo| {
                    let percent = combo.active_id().as_deref() == Some("percent");
                    this.controls.pages.scale_percent_label.set_visible(percent);
                    this.controls.pages.scale_spin.set_visible(percent);
                    this.controls.pages.scale_spin.set_sensitive(percent);
                    this.user_changed();
                });
        }
        {
            let this = self.clone();
            let previous_per_sheet = Rc::new(Cell::new(1u32));
            self.controls
                .sheet
                .per_sheet_combo
                .connect_changed(move |combo| {
                    let per_sheet = combo
                        .active_id()
                        .and_then(|id| id.parse::<u32>().ok())
                        .unwrap_or(1);
                    this.controls.sheet.order_combo.set_sensitive(per_sheet > 1);
                    // Várias páginas por folha em tamanho real sairia
                    // cortado: ao ligar o modo, a escala vira "ajustar",
                    // com aviso. Se a pessoa voltar ao tamanho real depois,
                    // o aviso de corte fica visível no resumo.
                    let auto_fit = !this.state.flags.applying.get()
                        && previous_per_sheet.get() == 1
                        && per_sheet > 1
                        && this.controls.pages.scale_combo.active_id().as_deref() == Some("actual");
                    previous_per_sheet.set(per_sheet);
                    this.user_changed();
                    if auto_fit {
                        this.controls.pages.scale_combo.set_active_id(Some("fit"));
                        this.show_toast(&tr("Scale changed to “Fit to page”: actual size would cut off the pages per sheet."));
                        this.repaint_dialog();
                    }
                });
        }
        {
            let this = self.clone();
            self.controls.pages.paper_combo.connect_changed(move |_| {
                this.sync_custom_paper_row();
                this.user_changed();
            });
        }
        let this = self.clone();
        for widget in [
            this.controls.sheet.margin_spin.clone(),
            this.controls.pages.custom_paper_width_spin.clone(),
            this.controls.pages.custom_paper_height_spin.clone(),
            this.controls.pages.scale_spin.clone(),
            this.controls.pages.from_spin.clone(),
            this.controls.pages.to_spin.clone(),
        ] {
            let this = self.clone();
            widget.connect_value_changed(move |_| this.user_changed());
        }
        let this = self.clone();
        for combo in [
            this.controls.pages.orientation_combo.clone(),
            this.controls.sheet.color_combo.clone(),
            this.controls.sheet.duplex_combo.clone(),
            this.controls.sheet.rotation_combo.clone(),
            this.controls.sheet.order_combo.clone(),
        ] {
            let this = self.clone();
            combo.connect_changed(move |_| this.user_changed());
        }
        {
            let this = self.clone();
            self.controls
                .pages
                .collate_check
                .connect_toggled(move |_| this.user_changed());
        }
        {
            // Ligar/desligar marcas muda a folha: prévia e
            // resumo do caminho acompanham na hora.
            let this = self.clone();
            self.controls
                .sheet
                .marks_check
                .connect_toggled(move |_| this.user_changed());
        }
        {
            let this = self.clone();
            self.controls
                .sheet
                .notes_check
                .connect_toggled(move |_| this.user_changed());
        }
        {
            let this = self.clone();
            self.controls
                .sheet
                .booklet_check
                .connect_toggled(move |check| {
                    let booklet = check.is_active();
                    // O livreto fixa 2 por folha deitada em linhas:
                    // trava o que ele manda, sem apagar a escolha
                    // anterior (desligar devolve como estava).
                    this.controls.sheet.per_sheet_combo.set_sensitive(!booklet);
                    this.controls.sheet.order_combo.set_sensitive(
                        !booklet
                            && this
                                .controls
                                .sheet
                                .per_sheet_combo
                                .active_id()
                                .and_then(|id| id.parse::<u32>().ok())
                                .unwrap_or(1)
                                > 1,
                    );
                    this.controls
                        .pages
                        .orientation_combo
                        .set_sensitive(!booklet);
                    let auto_fit = booklet
                        && !this.state.flags.applying.get()
                        && this.controls.pages.scale_combo.active_id().as_deref()
                            == Some("actual");
                    this.user_changed();
                    if auto_fit {
                        this.controls.pages.scale_combo.set_active_id(Some("fit"));
                        this.show_toast(&tr("Scale changed to “Fit to page”: actual size does not fit the booklet sheet."));
                        this.repaint_dialog();
                    }
                });
        }
    }

    /// Salvar como PDF não tem máquina: a aba de opções some
    /// (decisão do usuário); se ela estava aberta, volta para
    /// a Página antes de esconder. Impressora traz a aba de
    /// volta, sem trocar a aba aberta.
    fn sync_printer_tab(&self, is_file: bool) {
        if is_file && self.shell.printer_button.is_active() {
            self.shell.page_button.set_active(true);
        }
        self.shell.printer_button.set_visible(!is_file);
    }

    /// Troca de destino: arquivo mostra caminho, impressora aplica
    /// opções lembradas e atualiza o duplex.
    fn on_destination_changed(self: &Rc<Self>, combo: &crate::paper_combo::PrintCombo) {
        let by_program = self.state.flags.applying.get();
        if !by_program {
            self.state.flags.destination_touched.set(true);
            self.state.flags.controls_touched.set(true);
        }
        let destination = combo
            .active_id()
            .map(|id| id.to_string())
            .unwrap_or_else(|| "default".to_string());
        let is_file = destination == "file";
        self.controls.destination.file_label.set_visible(is_file);
        self.controls.destination.file_row.set_visible(is_file);
        self.sync_printer_tab(is_file);
        let printer = destination
            .strip_prefix("printer:")
            .map(|name| name.to_string());
        self.update_duplex(printer.clone());
        // Memória por impressora: na troca feita pela pessoa,
        // aplica sempre; na chegada da descoberta, só se ela
        // ainda não mexeu nas opções.
        if let Some(printer) = &printer {
            if !by_program || !self.state.flags.controls_touched.get() {
                let (applied, warned) = self.apply_remembered(printer);
                if applied && !warned {
                    self.show_toast(&trf(
                        "Remembered options for {printer} applied.",
                        &[("printer", printer.clone())],
                    ));
                }
            }
        }
        self.state.preview.dirty.set(true);
        self.refresh_summary();
    }
    /// Navegação da prévia por folha (nunca renderiza o documento
    /// inteiro: só a folha pedida).
    pub(crate) fn wire_preview_navigation(self: &Rc<Self>) {
        // Navegação da prévia por folha (nunca renderiza o documento
        // inteiro: só a folha pedida).
        {
            let this = self.clone();
            self.shell
                .preview
                .previous_sheet_button
                .connect_clicked(move |_| {
                    this.state
                        .preview
                        .sheet_index
                        .set(this.state.preview.sheet_index.get().saturating_sub(1));
                    this.state.preview.dirty.set(true);
                    this.refresh_summary();
                });
        }
        {
            let this = self.clone();
            self.shell
                .preview
                .next_sheet_button
                .connect_clicked(move |_| {
                    let total = this.state.preview.total_sheets.get().max(1);
                    this.state
                        .preview
                        .sheet_index
                        .set((this.state.preview.sheet_index.get() + 1).min(total - 1));
                    this.state.preview.dirty.set(true);
                    this.refresh_summary();
                });
        }
    }

    /// Escolha do arquivo de destino: abre na pasta do documento,
    /// filtrando PDF, e completa a extensão se faltar.
    pub(crate) fn wire_file_chooser(self: &Rc<Self>) {
        // Escolha do arquivo de destino: abre na pasta do documento,
        // filtrando PDF, e completa a extensão se faltar.
        {
            let this = self.clone();
            let window = this.controller.chrome.window.clone();
            let document_dir = this
                .document_path
                .parent()
                .map(|parent| parent.to_path_buf());
            self.controls
                .destination
                .choose_file_button
                .connect_clicked(move |_| {
                    let file_dialog = gtk::FileChooserNative::builder()
                        .title(tr("Save PDF"))
                        .accept_label(tr("Save"))
                        .cancel_label(tr("Cancel"))
                        .action(gtk::FileChooserAction::Save)
                        .transient_for(&window)
                        .modal(true)
                        .build();
                    file_dialog.set_current_name(&this.default_file_name);
                    if let Some(dir) = &document_dir {
                        let folder = gtk::gio::File::for_path(dir);
                        let _ = file_dialog.set_current_folder(Some(&folder));
                    }
                    let filter = gtk::FileFilter::new();
                    filter.set_name(Some(&tr("PDF documents")));
                    filter.add_mime_type("application/pdf");
                    filter.add_pattern("*.pdf");
                    file_dialog.add_filter(&filter);
                    let this = this.clone();
                    file_dialog.connect_response(move |dialog, response| {
                        if response == gtk::ResponseType::Accept {
                            if let Some(path) = dialog.file().and_then(|file| file.path()) {
                                let path = if path
                                    .extension()
                                    .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"))
                                {
                                    path
                                } else {
                                    path.with_extension("pdf")
                                };
                                this.controls
                                    .destination
                                    .file_path_label
                                    .set_text(&path.display().to_string());
                                this.controls
                                    .destination
                                    .file_path_label
                                    .set_tooltip_text(Some(&path.display().to_string()));
                                *this.state.file_path.borrow_mut() = Some(path);
                                this.user_changed();
                            }
                        }
                        dialog.destroy();
                    });
                    file_dialog.show();
                });
        }
    }

    /// Aplica o resultado da descoberta de impressoras sem fechar
    /// nem reabrir: preenche o destino, pré-seleciona a última
    /// impressora usada (ou a padrão, ou a primeira) e mostra o
    /// erro em português quando ela falha. Se a pessoa já escolheu
    /// um destino na mão, a escolha dela fica.
    pub(crate) fn apply_discovery(&self, result: PrinterDiscoveryResult) {
        self.controls.destination.discovery_spinner.stop();
        self.controls
            .destination
            .discovery_spinner
            .set_visible(false);
        let previous = self
            .controls
            .destination
            .destination_combo
            .active_id()
            .map(|id| id.to_string())
            .unwrap_or_default();
        let user_chose = self.state.flags.destination_touched.get();
        // Lista, destino e aviso calculados antes de tocar no
        // combo: conferência da pré-carga que traz o mesmo não
        // reconstrói nada (reconstruir igual dava mexida).
        let (items, target, notice): (Vec<(String, String)>, String, Option<String>) = match result
        {
            Ok(printers) if !printers.is_empty() => {
                let mut items: Vec<(String, String)> = printers
                    .iter()
                    .map(|printer| {
                        let label = if printer.is_default {
                            trf("{printer} (default)", &[("printer", printer.name.clone())])
                        } else {
                            printer.name.clone()
                        };
                        (format!("printer:{}", printer.name), label)
                    })
                    .collect();
                items.push(("file".to_string(), tr("Save as PDF…")));
                let target = if user_chose
                    && (previous == "file"
                        || printers
                            .iter()
                            .any(|printer| previous == format!("printer:{}", printer.name)))
                {
                    previous.clone()
                } else if let Some(last) = self
                    .last_printer
                    .as_ref()
                    .filter(|last| printers.iter().any(|printer| &printer.name == *last))
                {
                    format!("printer:{last}")
                } else {
                    let chosen = printers
                        .iter()
                        .find(|printer| printer.is_default)
                        .unwrap_or(&printers[0]);
                    format!("printer:{}", chosen.name)
                };
                (items, target, None)
            }
            Ok(_) => (
                vec![
                    ("none".to_string(), tr("No printer found")),
                    ("file".to_string(), tr("Save as PDF…")),
                ],
                "file".to_string(),
                Some(tr("No printer found")),
            ),
            Err(error) => (
                vec![
                    ("default".to_string(), tr("System default printer")),
                    ("file".to_string(), tr("Save as PDF…")),
                ],
                if user_chose && (previous == "file" || previous == "default") {
                    previous.clone()
                } else {
                    "file".to_string()
                },
                Some(error.message),
            ),
        };
        self.controls.destination.discovery_box.set_visible(false);
        if self.controls.destination.destination_combo.items() == items && previous == target {
            if let Some(notice) = notice {
                self.show_discovery_notice(&notice, None);
            }
            self.repaint_dialog();
            return;
        }
        self.state.flags.applying.set(true);
        self.controls.destination.destination_combo.remove_all();
        for (id, label) in &items {
            self.controls
                .destination
                .destination_combo
                .append(Some(id), label);
        }
        self.controls
            .destination
            .destination_combo
            .set_active_id(Some(&target));
        self.state.flags.applying.set(false);
        if let Some(notice) = notice {
            self.show_discovery_notice(&notice, None);
        }
        self.repaint_dialog();
    }

    /// Descoberta sem impressora ou com erro: toast sobre o
    /// diálogo com "Procurar de novo" no próprio toast, só com
    /// a frase simples — detalhe de bastidor não ajuda quem só
    /// quer imprimir; no corpo, nada — a linha de descoberta some.
    fn show_discovery_notice(&self, message: &str, _detail: Option<&str>) {
        self.show_toast_with_retry(message);
        let destination = &self.controls.destination;
        destination.discovery_spinner.stop();
        destination.discovery_spinner.set_visible(false);
        destination.discovery_label.set_text("");
        destination.discovery_box.set_visible(false);
    }

    pub(crate) fn start_discovery(&self, force_refresh: bool) {
        self.controls
            .destination
            .discovery_spinner
            .set_visible(true);
        self.controls.destination.discovery_spinner.start();
        self.controls
            .destination
            .discovery_label
            .set_text(&tr("Searching for printers…"));
        self.controls.destination.discovery_box.set_visible(true);
        *self.state.discovery_rx.borrow_mut() = Some(discover_printers_async(
            self.backend.clone(),
            force_refresh,
            Some(self.state.wake.wake.clone()),
        ));
    }

    /// Abertura a partir da pré-carga: os widgets já nasceram
    /// com destino/papel/frente e verso finais; aqui só entra
    /// a aba de opções, a memória da inicial e a conferência
    /// do que estiver vencido, em segundo plano. Fresco não
    /// sonda nada — abre pronto e fica pronto.
    pub(crate) fn start_initial_discovery(
        self: &Rc<Self>,
        preloaded: &crate::print_preload::PreloadedPrintOptions,
    ) {
        if !self.cups_available {
            // Sem CUPS, o destino já é arquivo: nota do frente e
            // verso e resumo coerentes desde a abertura.
            self.rebuild_duplex_items(None);
            return;
        }
        if preloaded.printers.is_none() {
            // Nada pré-carregado ainda: busca em segundo plano
            // como antes (o diálogo nasce "Procurando…").
            self.start_discovery(false);
            return;
        }
        match &preloaded.initial_printer {
            Some(printer) => {
                self.rebuild_printer_options(Some(printer), preloaded.announcement.as_ref());
                let (applied, warned) = self.apply_remembered(printer);
                if applied && !warned {
                    self.show_toast(&trf(
                        "Remembered options for {printer} applied.",
                        &[("printer", printer.clone())],
                    ));
                }
                if !preloaded.announcement_fresh {
                    // Confere o anúncio vencido sem trocar a
                    // tela: igual não reconstrói nada.
                    self.update_duplex(Some(printer.clone()));
                }
            }
            None => {
                self.rebuild_duplex_items(None);
                if preloaded.printers_fresh {
                    self.show_discovery_notice(&tr("No printer found"), None);
                }
            }
        }
        if !preloaded.printers_fresh {
            // Confere a lista vencida em segundo plano, sem
            // spinner na tela já pronta: igual não mexe em nada.
            *self.state.discovery_rx.borrow_mut() = Some(discover_printers_async(
                self.backend.clone(),
                false,
                Some(self.state.wake.wake.clone()),
            ));
        }
    }

    /// Envio de verdade, depois de validado (e confirmado, nas
    /// cópias do manual). O diálogo de opções NÃO fecha: fica
    /// inativo atrás da janela de progresso, que acompanha a
    /// impressão até terminar, cancelar ou pedir a virada.
    /// Erro imediato fecha o progresso e devolve as opções.
    pub(crate) fn do_submit(&self, choice: DialogChoice, manual_plan: Option<ManualDuplexPlan>) {
        // Clicou Imprimir: prévia enfileirada que ninguém
        // mais quer não segura o envio.
        cancel_print_previews(self.state.preview.owner);
        // Lembra as opções desta impressora para a próxima vez
        // (intervalo/cópias/arquivo nunca entram na memória).
        if let Some(printer) = &choice.options.printer {
            let mut settings = crate::session::current_app_settings();
            settings
                .print_options_by_printer
                .insert(printer.clone(), remembered_from_choice(&choice));
            settings.last_printer = Some(printer.clone());
            if let Err(error) = crate::session::save_current_app_settings(&settings) {
                self.controller.show_toast(&trf(
                    "Could not remember this printer's options: {error}",
                    &[("error", error.to_string())],
                ));
            }
        }
        // Cabeçalho do progresso: impressora, páginas e folhas.
        let summary = print_summary(&choice.options, self.page_count, manual_plan.is_some()).ok();
        let total_pages = summary.as_ref().map(|summary| {
            summary
                .composed_sheets_per_copy
                .saturating_mul(summary.copies)
        });
        let destination = match &choice.options.print_to_file {
            Some(path) => path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string()),
            None => choice
                .options
                .printer
                .clone()
                .unwrap_or_else(|| tr("Default printer")),
        };
        let document = self
            .document_path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let header = format!(
            "{document}\n{destination} · {}",
            summary
                .map(|summary| summary.describe())
                .unwrap_or_default()
        );
        let progress = crate::print_progress::PrintProgress::open(
            &self.controller,
            &self.shell.dialog,
            &self.shell.content,
            header,
            total_pages,
            manual_plan.is_some(),
        );
        let result = if let Some(plan) = &manual_plan {
            self.controller
                .submit_manual_pass(&choice.options, plan, ManualPassKind::Front)
        } else if choice.is_file() {
            self.controller.submit_print_job(
                choice.options.clone(),
                PrintExpectation::File {
                    options: choice.options.clone(),
                },
            )
        } else {
            self.controller
                .submit_print_job(choice.options.clone(), PrintExpectation::Normal)
        };
        if let Err(error) = result {
            progress.return_to_options();
            self.show_toast(&trf("Printing failed: {error}", &[("error", error)]));
        }
    }

    /// Cancelar, fechar (cancela prévia enfileirada) e Imprimir
    /// (valida antes de fechar; cópias no manual confirmam).
    pub(crate) fn wire_actions(self: &Rc<Self>) {
        let this = self.clone();
        self.shell
            .cancel_button
            .connect_clicked(move |_| this.shell.dialog.close());
        // Fechar o diálogo (botão, Esc, janela) cancela a prévia
        // enfileirada: ela não tem mais para onde ir.
        let this = self.clone();
        self.shell.dialog.connect_close_request(move |_| {
            // Imprimindo: o diálogo fica aberto e inativo atrás
            // do progresso; fechar só pelo progresso.
            if this.controller.runtime.print_progress.borrow().is_some() {
                return gtk::glib::Propagation::Stop;
            }
            cancel_print_previews(this.state.preview.owner);
            gtk::glib::Propagation::Proceed
        });
        {
            let this = self.clone();
            self.shell.submit_button.connect_clicked(move |_| {
                match this
                    .controls
                    .destination
                    .destination_combo
                    .active_id()
                    .as_deref()
                {
                    Some("searching") => {
                        this.show_toast(&tr(
                            "Still searching for printers. You can already choose “Save as PDF…”.",
                        ));
                        return;
                    }
                    Some("none") => {
                        this.show_toast_with_retry(&tr("No printer found"));
                        return;
                    }
                    _ => {}
                }
                let choice = this.collect_choice();
                if !choice.is_file() && !this.cups_available {
                    this.show_toast(&tr(
                        "Printing is not available on this computer. Save as PDF instead.",
                    ));
                    return;
                }
                // Validação antes de fechar: opção inválida ou
                // incompatível mostra a mensagem aqui e nada é enviado.
                let validated =
                    match validate_choice(&choice, this.page_count, this.automatic_support()) {
                        Ok(validated) => validated,
                        Err(error) => {
                            this.show_toast(&error);
                            this.refresh_summary();
                            return;
                        }
                    };
                let manual_plan = validated.manual_plan;
                // Cópias no manual: confirmação explícita, porque a
                // pilha junta as cópias e a ordem final exige separar.
                if let Some(plan) = &manual_plan {
                    let front_sheets = plan
                        .passes
                        .first()
                        .map(|pass| pass.sheet_count())
                        .unwrap_or(0);
                    if let Some(warning) = manual_copies_warning(plan.copies, front_sheets) {
                        let confirm = adw::AlertDialog::builder()
                            .heading(tr("Print several copies in manual two-sided printing?"))
                            .body(warning)
                            .build();
                        confirm.add_response("back", &tr("Back"));
                        confirm.add_response("print", &tr("Print anyway"));
                        confirm
                            .set_response_appearance("print", adw::ResponseAppearance::Suggested);
                        confirm.set_default_response(Some("back"));
                        confirm.set_close_response("back");
                        let choice = choice.clone();
                        let manual_plan = manual_plan.clone();
                        let this_for_confirm = this.clone();
                        confirm.connect_response(None, move |_, response| {
                            if response == "print" {
                                this_for_confirm.do_submit(choice.clone(), manual_plan.clone());
                            }
                        });
                        confirm.present(Some(&this.shell.dialog));
                        return;
                    }
                }
                this.do_submit(choice, manual_plan);
            });
        }
    }
}
