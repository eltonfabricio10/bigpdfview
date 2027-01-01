//! Janela de progresso da impressão: o diálogo de opções fica
//! aberto e inativo atrás, e esta janela acompanha em tempo real
//! — enviando, na fila, imprimindo página X de Y (quando a
//! impressora informa), vire a pilha no frente e verso manual e
//! terminou. O botão Cancelar cancela aquela impressão na hora:
//! o preparo local, o trabalho na fila e a passada que ainda não
//! foi enviada. Linguagem simples, sem bastidores.

use crate::app::ViewerController;
use crate::i18n::{tr, trf};
use crate::print_tracking::{query_tracked_job, TrackedJob, TrackedState};
use crate::printing::PrintBackend;
use gtk4 as gtk;
use gtk4::prelude::*;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};

type Action = Box<dyn Fn()>;

/// Etapa mostrada na lista de etapas.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProgressStep {
    Sending,
    Queued,
    Printing,
    Flip,
    Done,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Working,
    Decision,
    Finished,
    Failed,
}

pub(crate) struct PrintProgress {
    window: gtk::Window,
    print_dialog: gtk::Window,
    print_content: gtk::Box,
    controller: Weak<ViewerController>,
    heading: gtk::Label,
    steps_label: gtk::Label,
    dynamic_label: gtk::Label,
    alert_label: gtk::Label,
    elapsed_label: gtk::Label,
    bar: gtk::ProgressBar,
    spinner: gtk::Spinner,
    cancel_button: gtk::Button,
    secondary_button: gtk::Button,
    primary_button: gtk::Button,
    mode: Cell<Mode>,
    cancelling: Cell<bool>,
    manual: Cell<bool>,
    total_pages: Cell<Option<u32>>,
    job_id: RefCell<Option<String>>,
    tracking_stop: Arc<AtomicBool>,
    primary_action: RefCell<Option<Action>>,
    secondary_action: RefCell<Option<Action>>,
    started: Instant,
}

impl PrintProgress {
    /// Abre o progresso sobre o diálogo de opções (que fica
    /// inativo) e registra a sessão no controlador.
    pub(crate) fn open(
        controller: &Rc<ViewerController>,
        print_dialog: &gtk::Window,
        print_content: &gtk::Box,
        header: String,
        total_pages: Option<u32>,
        manual: bool,
    ) -> Rc<Self> {
        let window = gtk::Window::new();
        window.set_transient_for(Some(print_dialog));
        window.set_modal(true);
        window.set_title(Some(&tr("Printing")));
        window.set_default_size(460, 0);
        window.set_resizable(false);
        window.set_deletable(false);

        let content = gtk::Box::new(gtk::Orientation::Vertical, 10);
        content.set_margin_top(18);
        content.set_margin_bottom(18);
        content.set_margin_start(18);
        content.set_margin_end(18);

        let header_label = gtk::Label::new(Some(&header));
        header_label.set_xalign(0.0);
        header_label.set_wrap(true);
        header_label.add_css_class("dim-label");
        content.append(&header_label);

        let heading = gtk::Label::new(Some(&tr("Sending the document…")));
        heading.add_css_class("title-2");
        heading.set_xalign(0.0);
        heading.set_wrap(true);
        content.append(&heading);

        let steps_label = gtk::Label::new(None);
        steps_label.set_xalign(0.0);
        steps_label.set_wrap(true);
        content.append(&steps_label);

        let bar_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let spinner = gtk::Spinner::new();
        spinner.start();
        let bar = gtk::ProgressBar::new();
        bar.set_hexpand(true);
        bar.set_valign(gtk::Align::Center);
        bar_row.append(&spinner);
        bar_row.append(&bar);
        content.append(&bar_row);

        let dynamic_label = gtk::Label::new(None);
        dynamic_label.set_xalign(0.0);
        dynamic_label.set_wrap(true);
        content.append(&dynamic_label);

        let alert_label = gtk::Label::new(None);
        alert_label.set_xalign(0.0);
        alert_label.set_wrap(true);
        alert_label.add_css_class("warning");
        alert_label.set_visible(false);
        content.append(&alert_label);

        let elapsed_label = gtk::Label::new(None);
        elapsed_label.set_xalign(0.0);
        elapsed_label.add_css_class("dim-label");
        content.append(&elapsed_label);

        let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        actions.set_halign(gtk::Align::End);
        actions.set_margin_top(6);
        let cancel_button = gtk::Button::with_label(&tr("Cancel printing"));
        cancel_button.add_css_class("destructive-action");
        let secondary_button = gtk::Button::new();
        secondary_button.set_visible(false);
        let primary_button = gtk::Button::new();
        primary_button.add_css_class("suggested-action");
        primary_button.set_visible(false);
        actions.append(&cancel_button);
        actions.append(&secondary_button);
        actions.append(&primary_button);
        content.append(&actions);
        window.set_child(Some(&content));

        let progress = Rc::new(Self {
            window,
            print_dialog: print_dialog.clone(),
            print_content: print_content.clone(),
            controller: Rc::downgrade(controller),
            heading,
            steps_label,
            dynamic_label,
            alert_label,
            elapsed_label,
            bar,
            spinner,
            cancel_button,
            secondary_button,
            primary_button,
            mode: Cell::new(Mode::Working),
            cancelling: Cell::new(false),
            manual: Cell::new(manual),
            total_pages: Cell::new(total_pages),
            job_id: RefCell::new(None),
            tracking_stop: Arc::new(AtomicBool::new(false)),
            primary_action: RefCell::new(None),
            secondary_action: RefCell::new(None),
            started: Instant::now(),
        });
        progress.render_steps(ProgressStep::Sending, None);
        progress.update_elapsed();

        // Diálogo de opções inativo enquanto imprime.
        print_content.set_sensitive(false);
        *controller.runtime.print_progress.borrow_mut() = Some(progress.clone());

        {
            let weak = Rc::downgrade(&progress);
            progress.cancel_button.connect_clicked(move |_| {
                if let Some(progress) = weak.upgrade() {
                    progress.request_cancel();
                }
            });
        }
        {
            let weak = Rc::downgrade(&progress);
            progress.primary_button.connect_clicked(move |_| {
                if let Some(progress) = weak.upgrade() {
                    if let Some(action) = progress.primary_action.borrow_mut().take() {
                        action();
                    }
                }
            });
        }
        {
            let weak = Rc::downgrade(&progress);
            progress.secondary_button.connect_clicked(move |_| {
                if let Some(progress) = weak.upgrade() {
                    if let Some(action) = progress.secondary_action.borrow_mut().take() {
                        action();
                    }
                }
            });
        }
        {
            let weak = Rc::downgrade(&progress);
            progress.window.connect_close_request(move |_| {
                let Some(progress) = weak.upgrade() else {
                    return gtk::glib::Propagation::Proceed;
                };
                match progress.mode.get() {
                    // Trabalhando: fechar não some com a impressão;
                    // quem cancela é o botão Cancelar.
                    Mode::Working => gtk::glib::Propagation::Stop,
                    Mode::Decision => {
                        if let Some(action) = progress.secondary_action.borrow_mut().take() {
                            action();
                        }
                        gtk::glib::Propagation::Stop
                    }
                    Mode::Finished | Mode::Failed => gtk::glib::Propagation::Proceed,
                }
            });
        }
        // Tempo decorrido e barra andando enquanto não há número.
        {
            let weak = Rc::downgrade(&progress);
            gtk::glib::timeout_add_local(Duration::from_millis(500), move || {
                let Some(progress) = weak.upgrade() else {
                    return gtk::glib::ControlFlow::Break;
                };
                if !progress.window.is_visible() {
                    return gtk::glib::ControlFlow::Break;
                }
                progress.update_elapsed();
                if progress.mode.get() == Mode::Working && progress.bar.fraction() == 0.0 {
                    progress.bar.pulse();
                }
                gtk::glib::ControlFlow::Continue
            });
        }
        progress.window.present();
        progress.cancel_button.grab_focus();
        progress
    }

    fn update_elapsed(&self) {
        let seconds = self.started.elapsed().as_secs();
        let text = if seconds >= 60 {
            trf(
                "Elapsed: {minutes} min {seconds} s",
                &[
                    ("minutes", (seconds / 60).to_string()),
                    ("seconds", (seconds % 60).to_string()),
                ],
            )
        } else {
            trf("Elapsed: {seconds} s", &[("seconds", seconds.to_string())])
        };
        self.elapsed_label.set_text(&text);
    }

    /// Lista de etapas com a atual marcada.
    fn render_steps(&self, current: ProgressStep, page: Option<u32>) {
        let printing = match (page, self.total_pages.get()) {
            (Some(page), Some(total)) => trf(
                "Printing page {page} of {total}",
                &[("page", page.to_string()), ("total", total.to_string())],
            ),
            _ => tr("Printing now"),
        };
        let mut steps: Vec<(ProgressStep, String)> = vec![
            (ProgressStep::Sending, tr("Sending the document")),
            (ProgressStep::Queued, tr("In line")),
            (ProgressStep::Printing, printing),
        ];
        if self.manual.get() {
            steps.push((ProgressStep::Flip, tr("Flip the stack")));
        }
        steps.push((ProgressStep::Done, tr("Finished")));
        let order = |step: ProgressStep| match step {
            ProgressStep::Sending => 0,
            ProgressStep::Queued => 1,
            ProgressStep::Printing => 2,
            ProgressStep::Flip => 3,
            ProgressStep::Done => 4,
        };
        let text = steps
            .iter()
            .map(|(step, label)| {
                let mark = if order(*step) < order(current) {
                    "✓"
                } else if *step == current {
                    "●"
                } else {
                    "○"
                };
                format!("{mark} {label}")
            })
            .collect::<Vec<_>>()
            .join("\n");
        self.steps_label.set_text(&text);
    }

    pub(crate) fn is_cancelling(&self) -> bool {
        self.cancelling.get()
    }

    pub(crate) fn set_total_pages(&self, total: Option<u32>) {
        if total.is_some() {
            self.total_pages.set(total);
        }
    }

    pub(crate) fn set_manual(&self, manual: bool) {
        self.manual.set(manual);
    }

    /// Cancelar aquela impressão agora: preparo local, trabalho
    /// na fila e passada ainda não enviada (a bandeira impede o
    /// fluxo de pedir virada ou mandar o verso depois).
    fn request_cancel(&self) {
        if self.mode.get() != Mode::Working || self.cancelling.get() {
            return;
        }
        self.cancelling.set(true);
        self.cancel_button.set_sensitive(false);
        self.heading.set_text(&tr("Cancelling printing…"));
        self.dynamic_label.set_text(&tr(
            "Stopping this printing now. Sheets that already came out stay printed.",
        ));
        let Some(controller) = self.controller.upgrade() else {
            return;
        };
        let job_id = self.job_id.borrow().clone();
        match job_id {
            // Já entregue à impressora: cancela o trabalho dela.
            Some(job_id) => controller.cancel_cups_job_in_background(job_id),
            // Ainda preparando/enviando aqui: para o trabalho local.
            None => controller.cancel_print(),
        }
    }

    /// Cancelar não pegou: volta a acompanhar e diz o porquê,
    /// sem fingir que cancelou.
    pub(crate) fn cancel_failed(&self, message: &str) {
        self.cancelling.set(false);
        self.cancel_button.set_sensitive(true);
        self.heading.set_text(&tr("Printing…"));
        self.dynamic_label.set_text(message);
    }

    /// Começa a acompanhar o trabalho na fila. `on_final` recebe
    /// o retrato final, ou `None` quando não deu para acompanhar
    /// (aí quem chama decide com o que sabe, sem fingir).
    pub(crate) fn begin_tracking(
        self: &Rc<Self>,
        backend: PrintBackend,
        printer: Option<String>,
        job_id: String,
        pass_label: Option<String>,
        on_final: impl Fn(Option<TrackedJob>) + 'static,
    ) {
        *self.job_id.borrow_mut() = Some(job_id.clone());
        if backend.lpstat.is_none() {
            on_final(None);
            return;
        }
        self.tracking_stop.store(false, Ordering::Relaxed);
        let stop = self.tracking_stop.clone();
        let (sender, receiver) = mpsc::channel::<Option<TrackedJob>>();
        let receiver = RefCell::new(receiver);
        let weak = Rc::downgrade(self);
        let on_final = Rc::new(RefCell::new(Some(on_final)));
        let on_final_handler = on_final.clone();
        let token = crate::ui_dispatch::register(Rc::new(move || {
            let Some(progress) = weak.upgrade() else {
                return false;
            };
            let mut latest: Option<Option<TrackedJob>> = None;
            loop {
                match receiver.borrow().try_recv() {
                    Ok(update) => latest = Some(update),
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        if latest.is_none() {
                            if let Some(callback) = on_final_handler.borrow_mut().take() {
                                callback(None);
                            }
                            return false;
                        }
                        break;
                    }
                }
            }
            let Some(update) = latest else {
                return true;
            };
            match update {
                Some(job) => {
                    progress.apply_tracked(&job, pass_label.as_deref());
                    if job.state.is_final() {
                        if let Some(callback) = on_final_handler.borrow_mut().take() {
                            callback(Some(job));
                        }
                        return false;
                    }
                    true
                }
                None => {
                    if let Some(callback) = on_final_handler.borrow_mut().take() {
                        callback(None);
                    }
                    false
                }
            }
        }));
        let wake = crate::ui_dispatch::wake_fn(token);
        let spawned = thread::Builder::new()
            .name("bigpdfview-print-tracking".into())
            .spawn(move || {
                let mut failures = 0;
                while !stop.load(Ordering::Relaxed) {
                    match query_tracked_job(&backend, printer.as_deref(), &job_id) {
                        Some(job) => {
                            failures = 0;
                            let final_job = job.state.is_final();
                            if sender.send(Some(job)).is_err() || final_job {
                                wake();
                                return;
                            }
                        }
                        None => {
                            failures += 1;
                            if failures >= 3 {
                                let _ = sender.send(None);
                                wake();
                                return;
                            }
                        }
                    }
                    wake();
                    // Consulta leve, uma por segundo, só enquanto
                    // esta impressão está na fila.
                    for _ in 0..9 {
                        if stop.load(Ordering::Relaxed) {
                            return;
                        }
                        thread::sleep(Duration::from_millis(100));
                    }
                }
            });
        if spawned.is_err() {
            crate::ui_dispatch::unregister(token);
            if let Some(callback) = on_final.borrow_mut().take() {
                callback(None);
            }
        }
    }

    fn apply_tracked(&self, job: &TrackedJob, pass_label: Option<&str>) {
        if self.cancelling.get() && !job.state.is_final() {
            return;
        }
        let prefix = pass_label
            .map(|label| format!("{label} — "))
            .unwrap_or_default();
        match job.state {
            TrackedState::Queued => {
                self.render_steps(ProgressStep::Queued, None);
                self.heading.set_text(&format!("{prefix}{}", tr("In line")));
                let dynamic = match job.position {
                    Some(1) => tr("Next in line. Waiting for the printer."),
                    Some(position) => trf(
                        "Position {position} in line. Waiting for the printer.",
                        &[("position", position.to_string())],
                    ),
                    None => tr("Waiting for the printer."),
                };
                self.dynamic_label.set_text(&dynamic);
            }
            TrackedState::Printing | TrackedState::Held => {
                self.render_steps(ProgressStep::Printing, job.page);
                let heading = match (job.page, self.total_pages.get()) {
                    (Some(page), Some(total)) => trf(
                        "Printing page {page} of {total}",
                        &[("page", page.to_string()), ("total", total.to_string())],
                    ),
                    _ => tr("Printing…"),
                };
                self.heading.set_text(&format!("{prefix}{heading}"));
                let mut parts: Vec<String> = Vec::new();
                if let Some(percent) = job.percent {
                    parts.push(trf("{percent}% done", &[("percent", percent.to_string())]));
                    self.bar.set_fraction(f64::from(percent) / 100.0);
                } else if let (Some(page), Some(total)) = (job.page, self.total_pages.get()) {
                    if total > 0 {
                        self.bar
                            .set_fraction((f64::from(page) / f64::from(total)).min(1.0));
                    }
                }
                if job.page.is_none() && job.percent.is_none() {
                    parts.push(tr(
                        "This printer does not report the page; the stage above is what it reports.",
                    ));
                }
                if job.state == TrackedState::Held {
                    parts.push(tr("Paused at the printer."));
                }
                if let Some(message) = &job.message {
                    parts.push(message.clone());
                }
                self.dynamic_label.set_text(&parts.join(" "));
            }
            TrackedState::Completed => {
                self.render_steps(ProgressStep::Done, None);
                self.bar.set_fraction(1.0);
            }
            TrackedState::Cancelled | TrackedState::Aborted | TrackedState::Gone => {}
        }
        // Fila inteira em linguagem simples: quem está na
        // frente, nossa posição e quantos aguardam atrás.
        if !job.queue.is_empty() && !job.state.is_final() {
            let mut lines: Vec<String> = Vec::new();
            let ahead = job.queue.iter().take_while(|entry| !entry.ours).count();
            if ahead == 0 {
                lines.push(tr("No printing ahead of yours."));
            } else if ahead == 1 {
                lines.push(tr("1 printing ahead of yours."));
            } else {
                lines.push(trf(
                    "{count} printings ahead of yours.",
                    &[("count", ahead.to_string())],
                ));
            }
            for entry in &job.queue {
                let who = if entry.ours {
                    tr("Your document")
                } else {
                    tr("Another document")
                };
                let stage = match entry.state {
                    TrackedState::Printing => tr("printing"),
                    TrackedState::Held => tr("paused"),
                    _ => tr("waiting"),
                };
                lines.push(trf(
                    "{position}. {who} — {stage}",
                    &[
                        ("position", entry.position.to_string()),
                        ("who", who),
                        ("stage", stage),
                    ],
                ));
            }
            let current = self.dynamic_label.text();
            self.dynamic_label
                .set_text(&format!("{current}\n\n{}", lines.join("\n")));
        }
        let alerts = job
            .alerts
            .iter()
            .map(|alert| alert_text(alert))
            .collect::<Vec<_>>();
        if alerts.is_empty() {
            self.alert_label.set_visible(false);
        } else {
            self.alert_label.set_text(&alerts.join("\n"));
            self.alert_label.set_visible(true);
        }
    }

    fn show_buttons(
        &self,
        mode: Mode,
        primary: Option<(&str, Action)>,
        secondary: Option<(&str, Action)>,
    ) {
        self.mode.set(mode);
        self.spinner.stop();
        self.spinner.set_visible(false);
        self.cancel_button.set_visible(false);
        match primary {
            Some((label, action)) => {
                self.primary_button.set_label(label);
                self.primary_button.set_visible(true);
                *self.primary_action.borrow_mut() = Some(action);
            }
            None => self.primary_button.set_visible(false),
        }
        match secondary {
            Some((label, action)) => {
                self.secondary_button.set_label(label);
                self.secondary_button.set_visible(true);
                *self.secondary_action.borrow_mut() = Some(action);
            }
            None => self.secondary_button.set_visible(false),
        }
        self.window.set_deletable(true);
        if self.primary_button.is_visible() {
            self.primary_button.grab_focus();
        }
    }

    /// Terminou (ou cancelou): Fechar fecha o progresso e o
    /// diálogo de opções.
    pub(crate) fn finish(self: &Rc<Self>, heading: &str, dynamic: &str, full_bar: bool) {
        self.render_steps(ProgressStep::Done, None);
        self.heading.set_text(heading);
        self.dynamic_label.set_text(dynamic);
        self.alert_label.set_visible(false);
        if full_bar {
            self.bar.set_fraction(1.0);
        }
        let progress = self.clone();
        self.show_buttons(
            Mode::Finished,
            Some((&tr("OK"), Box::new(move || progress.close_both()))),
            None,
        );
    }

    /// Falhou: voltar às opções (diálogo reativa) ou fechar tudo.
    pub(crate) fn fail(self: &Rc<Self>, heading: &str, dynamic: &str) {
        self.heading.set_text(heading);
        self.dynamic_label.set_text(dynamic);
        let progress = self.clone();
        let progress_close = self.clone();
        self.show_buttons(
            Mode::Failed,
            Some((&tr("OK"), Box::new(move || progress_close.close_both()))),
            Some((
                &tr("Back to options"),
                Box::new(move || progress.return_to_options()),
            )),
        );
    }

    /// Frente saiu: etapa Vire a pilha, botão Já virei.
    pub(crate) fn ask_flip(
        self: &Rc<Self>,
        body: &str,
        on_flip: impl Fn() + 'static,
        on_cancel: impl Fn() + 'static,
    ) {
        self.render_steps(ProgressStep::Flip, None);
        self.heading.set_text(&tr("Flip the stack"));
        self.dynamic_label.set_text(body);
        self.bar.set_fraction(0.5);
        let progress = self.clone();
        self.show_buttons(
            Mode::Decision,
            Some((
                &tr("I flipped it"),
                Box::new(move || {
                    progress.resume_working(&tr("Sending the back…"));
                    on_flip();
                }),
            )),
            Some((&tr("Cancel (only the front was sent)"), Box::new(on_cancel))),
        );
    }

    /// Decisão genérica dentro do progresso (substituir arquivo,
    /// tentar o verso de novo).
    pub(crate) fn ask(
        self: &Rc<Self>,
        heading: &str,
        body: &str,
        primary_label: &str,
        on_primary: impl Fn() + 'static,
        secondary_label: &str,
        on_secondary: impl Fn() + 'static,
    ) {
        self.heading.set_text(heading);
        self.dynamic_label.set_text(body);
        let progress = self.clone();
        self.show_buttons(
            Mode::Decision,
            Some((
                primary_label,
                Box::new(move || {
                    progress.resume_working(&tr("Sending the document…"));
                    on_primary();
                }),
            )),
            Some((secondary_label, Box::new(on_secondary))),
        );
    }

    /// Volta a trabalhar (verso, nova tentativa): cancelar de
    /// novo disponível, etapas recomeçam no envio.
    pub(crate) fn resume_working(&self, heading: &str) {
        self.mode.set(Mode::Working);
        self.cancelling.set(false);
        *self.job_id.borrow_mut() = None;
        self.heading.set_text(heading);
        self.dynamic_label.set_text("");
        self.alert_label.set_visible(false);
        self.bar.set_fraction(0.0);
        self.spinner.set_visible(true);
        self.spinner.start();
        self.cancel_button.set_visible(true);
        self.cancel_button.set_sensitive(true);
        self.primary_button.set_visible(false);
        self.secondary_button.set_visible(false);
        self.window.set_deletable(false);
        self.render_steps(ProgressStep::Sending, None);
    }

    pub(crate) fn close_both(&self) {
        self.tracking_stop.store(true, Ordering::Relaxed);
        self.unregister();
        self.print_content.set_sensitive(true);
        self.window.close();
        self.print_dialog.close();
    }

    pub(crate) fn return_to_options(&self) {
        self.tracking_stop.store(true, Ordering::Relaxed);
        self.unregister();
        self.print_content.set_sensitive(true);
        self.window.close();
    }

    fn unregister(&self) {
        if let Some(controller) = self.controller.upgrade() {
            let mut slot = controller.runtime.print_progress.borrow_mut();
            if slot
                .as_ref()
                .is_some_and(|current| std::ptr::eq(current.as_ref(), self))
            {
                *slot = None;
            }
        }
    }
}

/// Alerta da impressora em linguagem simples.
fn alert_text(code: &str) -> String {
    let lower = code.to_lowercase();
    if lower.contains("media-empty") || lower.contains("media-needed") || lower.contains("tray") {
        tr("Out of paper or tray missing. Put paper in and printing continues.")
    } else if lower.contains("jam") {
        tr("Paper jam. Clear the jam at the printer.")
    } else if lower.contains("cover") || lower.contains("door") {
        tr("A cover or door is open at the printer.")
    } else if lower.contains("toner") || lower.contains("ink") || lower.contains("marker") {
        tr("Ink or toner is low or out.")
    } else if lower.contains("offline") || lower.contains("not-responding") {
        tr("The printer is not responding. Check it is on and connected.")
    } else if lower.contains("paused") {
        tr("Printing is paused at the printer.")
    } else {
        trf(
            "The printer reported a problem: {code}",
            &[("code", code.to_string())],
        )
    }
}
