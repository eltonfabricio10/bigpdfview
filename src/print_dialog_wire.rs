//! Ligação do diálogo de impressão: controles entre si, navegação
//! da prévia, escolha de arquivo, descoberta de impressoras,
//! tratador de eventos (descoberta/duplex/tamanhos/prévia) e envio.
//! Nenhuma regra nova aqui: as contas vivem em `print_choice` e a
//! leitura da escolha em `print_dialog`.

// ComboBoxText é o controle aprovado do diálogo (depreciado no GTK).
#![allow(deprecated)]

use crate::print_choice::{
    manual_copies_warning, remembered_from_choice, validate_choice, DialogChoice,
};
use crate::print_dialog::PrintDialog;
use crate::print_flow::PrintExpectation;
use crate::printing::{
    cached_printers, cancel_print_previews, discover_printers_async, ManualDuplexPlan,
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
        // Liga os controles entre si.
        {
            let this = self.clone();
            self.controls
                .destination
                .destination_combo
                .connect_changed(move |combo| this.on_destination_changed(combo));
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
                        this.shell.dialog_status.set_text(
                            "Escala trocada para “Ajustar à página”: em tamanho real, \
                     várias páginas por folha sairiam cortadas.",
                        );
                    }
                });
        }
        let this = self.clone();
        for widget in [
            this.controls.pages.margin_spin.clone(),
            this.controls.pages.scale_spin.clone(),
            this.controls.pages.from_spin.clone(),
            this.controls.pages.to_spin.clone(),
        ] {
            let this = self.clone();
            widget.connect_value_changed(move |_| this.user_changed());
        }
        let this = self.clone();
        for combo in [
            this.controls.pages.paper_combo.clone(),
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
    }

    /// Troca de destino: arquivo mostra caminho, impressora aplica
    /// opções lembradas e atualiza o duplex.
    fn on_destination_changed(&self, combo: &gtk::ComboBoxText) {
        let by_program = self.state.flags.applying.get();
        if !by_program {
            self.state.flags.destination_touched.set(true);
            self.state.flags.controls_touched.set(true);
            self.shell.dialog_status.set_text("");
        }
        let destination = combo
            .active_id()
            .map(|id| id.to_string())
            .unwrap_or_else(|| "default".to_string());
        let is_file = destination == "file";
        self.controls
            .destination
            .file_path_label
            .set_visible(is_file);
        self.controls
            .destination
            .choose_file_button
            .set_visible(is_file);
        let printer = destination
            .strip_prefix("printer:")
            .map(|name| name.to_string());
        self.update_duplex(printer.clone(), is_file);
        // Memória por impressora: na troca feita pela pessoa,
        // aplica sempre; na chegada da descoberta, só se ela
        // ainda não mexeu nas opções.
        if let Some(printer) = &printer {
            if (!by_program || !self.state.flags.controls_touched.get())
                && self.apply_remembered(printer)
                && self.shell.dialog_status.text().is_empty()
            {
                self.shell.dialog_status.set_text(&format!(
                    "Opções lembradas da impressora {printer} aplicadas."
                ));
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
                        .title("Salvar PDF")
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
                    filter.set_name(Some("Documentos PDF"));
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
        self.state.flags.applying.set(true);
        self.controls.destination.destination_combo.remove_all();
        let target = match result {
            Ok(printers) if !printers.is_empty() => {
                for printer in &printers {
                    let label = if printer.is_default {
                        format!("{} (padrão)", printer.name)
                    } else {
                        printer.name.clone()
                    };
                    self.controls
                        .destination
                        .destination_combo
                        .append(Some(&format!("printer:{}", printer.name)), &label);
                }
                self.controls
                    .destination
                    .destination_combo
                    .append(Some("file"), "Salvar como PDF…");
                self.controls.destination.discovery_label.set_visible(false);
                self.controls
                    .destination
                    .retry_discovery_button
                    .set_visible(false);
                if user_chose
                    && (previous == "file"
                        || printers
                            .iter()
                            .any(|printer| previous == format!("printer:{}", printer.name)))
                {
                    previous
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
                }
            }
            Ok(_) => {
                self.controls
                    .destination
                    .destination_combo
                    .append(Some("none"), "Nenhuma impressora encontrada");
                self.controls
                    .destination
                    .destination_combo
                    .append(Some("file"), "Salvar como PDF…");
                self.controls.destination.discovery_label.set_text(
                    "Nenhuma impressora foi encontrada. Verifique se ela está \
                 ligada e conectada e toque em “Procurar de novo”; você \
                 ainda pode salvar como PDF.",
                );
                self.controls.destination.discovery_label.set_visible(true);
                self.controls
                    .destination
                    .retry_discovery_button
                    .set_visible(true);
                if user_chose && previous == "file" {
                    previous
                } else {
                    "file".to_string()
                }
            }
            Err(error) => {
                self.controls
                    .destination
                    .destination_combo
                    .append(Some("default"), "Impressora padrão do sistema");
                self.controls
                    .destination
                    .destination_combo
                    .append(Some("file"), "Salvar como PDF…");
                self.controls.destination.discovery_label.set_text(&error);
                self.controls.destination.discovery_label.set_visible(true);
                self.controls
                    .destination
                    .retry_discovery_button
                    .set_visible(true);
                if user_chose && (previous == "file" || previous == "default") {
                    previous
                } else {
                    "file".to_string()
                }
            }
        };
        self.controls
            .destination
            .destination_combo
            .set_active_id(Some(&target));
        self.state.flags.applying.set(false);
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
            .set_text("Procurando impressoras…");
        self.controls.destination.discovery_label.set_visible(true);
        self.controls
            .destination
            .retry_discovery_button
            .set_visible(false);
        *self.state.discovery_rx.borrow_mut() = Some(discover_printers_async(
            self.backend.clone(),
            force_refresh,
            Some(self.state.wake.wake.clone()),
        ));
    }

    /// Descoberta inicial: cache da sessão ou busca em segundo
    /// plano; sem CUPS, o destino já é arquivo.
    pub(crate) fn start_initial_discovery(self: &Rc<Self>) {
        let this = self.clone();
        self.controls
            .destination
            .retry_discovery_button
            .connect_clicked(move |_| this.start_discovery(true));
        if self.cups_available {
            match cached_printers() {
                Some(printers) => self.apply_discovery(Ok(printers)),
                None => self.start_discovery(false),
            }
        } else {
            // Sem CUPS, o destino já é arquivo: nota do frente e
            // verso e resumo coerentes desde a abertura.
            self.rebuild_duplex_items(None, true);
        }
    }

    /// Envio de verdade, depois de validado (e confirmado, nas
    /// cópias do manual). Erro imediato mantém o diálogo aberto com
    /// as opções intactas; sucesso fecha e o fluxo guiado assume.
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
                self.controller.show_toast(&format!(
                    "Não foi possível lembrar as opções desta impressora: {error}"
                ));
            }
        }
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
        match result {
            Ok(()) => self.shell.dialog.close(),
            Err(error) => {
                self.shell
                    .dialog_status
                    .set_text(&format!("Falha na impressão: {error}"));
            }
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
                        this.shell.dialog_status.set_text(
                            "Aguarde um instante: ainda estamos procurando as impressoras. \
                         Você já pode escolher “Salvar como PDF…” se preferir.",
                        );
                        return;
                    }
                    Some("none") => {
                        this.shell.dialog_status.set_text(
                            "Nenhuma impressora foi encontrada. Toque em “Procurar de novo” \
                         ou escolha “Salvar como PDF…”.",
                        );
                        return;
                    }
                    _ => {}
                }
                let choice = this.collect_choice();
                if !choice.is_file() && !this.cups_available {
                    this.shell.dialog_status.set_text(
                        "Impressão indisponível: o comando lp não foi encontrado. \
                     Escolha salvar como PDF.",
                    );
                    return;
                }
                // Validação antes de fechar: opção inválida ou
                // incompatível mostra a mensagem aqui e nada é enviado.
                let validated =
                    match validate_choice(&choice, this.page_count, this.automatic_support()) {
                        Ok(validated) => validated,
                        Err(error) => {
                            this.shell.dialog_status.set_text(&error);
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
                            .heading("Imprimir várias cópias no frente e verso manual?")
                            .body(warning)
                            .build();
                        confirm.add_response("back", "Voltar");
                        confirm.add_response("print", "Imprimir assim mesmo");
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
