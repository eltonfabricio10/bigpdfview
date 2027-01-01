//! Acompanhamento de um trabalho já entregue à impressora:
//! consulta a fila em segundo plano e lê o que ela informa
//! (esperando, imprimindo, página, alerta, terminou, cancelado).
//! Nada é inventado: página e porcentagem só aparecem quando a
//! impressora informa; trabalho que some da fila sem registro de
//! término vira "saiu da fila", sem fingir que imprimiu.

use crate::printing::{run_command_with_timeout, PrintBackend};
use std::path::Path;
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

/// Etapa do trabalho na fila, como a impressora informa.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TrackedState {
    /// Esperando a vez na fila.
    Queued,
    /// Imprimindo agora.
    Printing,
    /// Segurado/pausado na fila (falta papel, tampa aberta…).
    Held,
    /// Terminou.
    Completed,
    /// Cancelado.
    Cancelled,
    /// Parou por erro na impressora.
    Aborted,
    /// Saiu da fila sem registro de como terminou.
    Gone,
}

impl TrackedState {
    pub(crate) fn is_final(self) -> bool {
        matches!(
            self,
            TrackedState::Completed
                | TrackedState::Cancelled
                | TrackedState::Aborted
                | TrackedState::Gone
        )
    }
}

/// O que a fila informou sobre o trabalho numa consulta.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TrackedJob {
    pub(crate) state: TrackedState,
    /// Posição na fila (1 = próximo/da vez), quando esperando.
    pub(crate) position: Option<usize>,
    /// Página/folha atual, só quando a impressora informa.
    pub(crate) page: Option<u32>,
    /// Porcentagem, só quando a impressora informa.
    pub(crate) percent: Option<u32>,
    /// Mensagem da impressora, como veio (já sem os códigos
    /// internos mais comuns, que viram alerta traduzido).
    pub(crate) message: Option<String>,
    /// Códigos de alerta conhecidos (sem papel, atolou…), para a
    /// interface traduzir em linguagem simples.
    pub(crate) alerts: Vec<String>,
    /// A fila inteira da impressora, na ordem: posição, se é o
    /// nosso trabalho e a etapa de cada um. Sem nome de ninguém:
    /// trabalho dos outros é só "outro documento".
    pub(crate) queue: Vec<QueueEntry>,
}

/// Um trabalho na fila da impressora.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct QueueEntry {
    pub(crate) position: usize,
    pub(crate) ours: bool,
    pub(crate) state: TrackedState,
}

/// Consulta a fila uma vez. `None` = não deu para acompanhar
/// (sem a ferramenta de consulta ou ela falhou): quem chama
/// mostra o enviado sem fingir acompanhamento.
pub(crate) fn query_tracked_job(
    backend: &PrintBackend,
    printer: Option<&str>,
    job_id: &str,
) -> Option<TrackedJob> {
    let lpstat = backend.lpstat.as_deref()?;
    let active = run_lpstat(lpstat, "not-completed", printer)?;
    if let Some(job) = parse_lpstat_jobs(&active, job_id, false) {
        return Some(with_printer_alerts(lpstat, printer, job));
    }
    let completed = run_lpstat(lpstat, "completed", printer)?;
    if let Some(job) = parse_lpstat_jobs(&completed, job_id, true) {
        return Some(job);
    }
    Some(TrackedJob {
        state: TrackedState::Gone,
        position: None,
        page: None,
        percent: None,
        message: None,
        alerts: Vec::new(),
        queue: Vec::new(),
    })
}

fn run_lpstat(lpstat: &Path, which: &str, printer: Option<&str>) -> Option<String> {
    let mut command = Command::new(lpstat);
    command
        .args(["-l", "-W", which, "-o"])
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .env("LC_MESSAGES", "C")
        .env("LANGUAGE", "C");
    if let Some(printer) = printer {
        command.arg(printer);
    }
    let cancel = AtomicBool::new(false);
    let output = run_command_with_timeout(&mut command, Duration::from_secs(5), &cancel).ok()?;
    if !output.status.success() {
        // Fila vazia também pode sair com erro ("no entries"):
        // a saída, vazia, é a resposta.
        let stderr = String::from_utf8_lossy(&output.stderr).to_lowercase();
        if stderr.contains("no entries") || stderr.contains("no destinations") {
            return Some(String::new());
        }
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Alertas da impressora (sem papel, tampa aberta…) entram no
/// mesmo retrato: são eles que explicam uma espera longa.
fn with_printer_alerts(lpstat: &Path, printer: Option<&str>, mut job: TrackedJob) -> TrackedJob {
    let Some(printer) = printer else {
        return job;
    };
    let mut command = Command::new(lpstat);
    command
        .args(["-l", "-p", printer])
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .env("LC_MESSAGES", "C")
        .env("LANGUAGE", "C");
    let cancel = AtomicBool::new(false);
    if let Ok(output) = run_command_with_timeout(&mut command, Duration::from_secs(5), &cancel) {
        let text = String::from_utf8_lossy(&output.stdout);
        for line in text.lines() {
            if let Some(alerts) = line.trim().strip_prefix("Alerts:") {
                for alert in split_alerts(alerts) {
                    if !job.alerts.contains(&alert) {
                        job.alerts.push(alert);
                    }
                }
            }
        }
    }
    job
}

fn split_alerts(text: &str) -> Vec<String> {
    text.split(|c: char| c == ',' || c.is_whitespace())
        .map(str::trim)
        .filter(|alert| !alert.is_empty() && *alert != "none")
        .map(str::to_string)
        .collect()
}

/// Lê a lista longa da fila e acha o trabalho pelo identificador.
/// A posição é a ordem na lista (1 = da vez).
pub(crate) fn parse_lpstat_jobs(
    text: &str,
    job_id: &str,
    completed_list: bool,
) -> Option<TrackedJob> {
    let mut position = 0usize;
    let mut current: Option<TrackedJob> = None;
    let mut queue: Vec<QueueEntry> = Vec::new();
    // Trabalho do bloco atual (nosso ou de outro), para a fila.
    let mut block: Option<TrackedJob> = None;
    let mut block_is_ours = false;
    for line in text.lines() {
        let indented = line.starts_with(|c: char| c.is_whitespace());
        if !indented {
            if let Some(job) = block.take() {
                queue.push(QueueEntry {
                    position: queue.len() + 1,
                    ours: block_is_ours,
                    state: job.state,
                });
                if block_is_ours {
                    current = Some(job);
                }
            }
            block_is_ours = false;
            let first = line.split_whitespace().next().unwrap_or("");
            if first.contains('-') {
                position += 1;
                block_is_ours = first == job_id;
                block = Some(TrackedJob {
                    state: if completed_list {
                        TrackedState::Completed
                    } else {
                        TrackedState::Queued
                    },
                    position: if completed_list { None } else { Some(position) },
                    page: None,
                    percent: None,
                    message: None,
                    alerts: Vec::new(),
                    queue: Vec::new(),
                });
            }
            continue;
        }
        let Some(job) = block.as_mut() else {
            continue;
        };
        let trimmed = line.trim();
        if let Some(status) = trimmed.strip_prefix("Status:") {
            apply_status(job, status.trim(), completed_list);
        } else if block_is_ours {
            if let Some(alerts) = trimmed.strip_prefix("Alerts:") {
                job.alerts = split_alerts(alerts);
            }
        }
    }
    if let Some(job) = block.take() {
        queue.push(QueueEntry {
            position: queue.len() + 1,
            ours: block_is_ours,
            state: job.state,
        });
        if block_is_ours {
            current = Some(job);
        }
    }
    current.map(|mut job| {
        job.queue = if completed_list { Vec::new() } else { queue };
        job
    })
}

fn apply_status(job: &mut TrackedJob, status: &str, completed_list: bool) {
    let lower = status.to_lowercase();
    job.page = extract_page(&lower).or(job.page);
    job.percent = extract_percent(&lower).or(job.percent);
    if completed_list {
        job.state = if lower.contains("cancel") {
            TrackedState::Cancelled
        } else if lower.contains("abort") || lower.contains("error") {
            TrackedState::Aborted
        } else {
            TrackedState::Completed
        };
        job.position = None;
    } else if lower.contains("held") || lower.contains("stopped") || lower.contains("paused") {
        job.state = TrackedState::Held;
    } else if lower.contains("processing")
        || lower.contains("printing")
        || lower.contains("job-printing")
    {
        job.state = TrackedState::Printing;
    } else if lower.contains("pending") || lower.contains("queued") || lower.contains("waiting") {
        job.state = TrackedState::Queued;
    }
    // Mensagem da impressora: o texto depois do código interno,
    // quando há texto de verdade para a pessoa.
    let message = status
        .split_once(" - ")
        .map(|(_, rest)| rest)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string);
    // Mensagem que só repete página/porcentagem já mostradas
    // não entra de novo (ainda mais no idioma da impressora).
    if message.is_some() && job.page.is_none() && job.percent.is_none() {
        job.message = message;
    }
}

/// Página informada pela impressora ("Printing page 3",
/// "impressions-completed: 3", "media-sheets-completed=3").
fn extract_page(lower: &str) -> Option<u32> {
    for marker in [
        "page ",
        "impressions-completed",
        "media-sheets-completed",
        "sheets-completed",
    ] {
        if let Some(rest) = lower.split(marker).nth(1) {
            let digits: String = rest
                .trim_start_matches(|c: char| !c.is_ascii_digit())
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            if let Ok(page) = digits.parse::<u32>() {
                if page > 0 {
                    return Some(page);
                }
            }
        }
    }
    None
}

fn extract_percent(lower: &str) -> Option<u32> {
    let before = lower.split('%').next()?;
    if before.len() == lower.len() {
        return None;
    }
    let digits: String = before
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_digit())
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    digits.parse::<u32>().ok().filter(|value| *value <= 100)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ACTIVE: &str = "\
Canon-G4010-series-41 elton 12345 Thu 01 Jan 2027 01:00:00
\tStatus: job-printing - Printing page 3, 40% complete
\tAlerts: none
\tqueued for Canon-G4010-series
Canon-G4010-series-42 elton 999 Thu 01 Jan 2027 01:01:00
\tStatus: job-queued
\tAlerts: media-empty, cover-open
\tqueued for Canon-G4010-series
";

    #[test]
    fn printing_job_reports_page_and_percent() {
        let job = parse_lpstat_jobs(ACTIVE, "Canon-G4010-series-41", false).unwrap();
        assert_eq!(job.state, TrackedState::Printing);
        assert_eq!(job.position, Some(1));
        assert_eq!(job.page, Some(3));
        assert_eq!(job.percent, Some(40));
    }

    #[test]
    fn queued_job_reports_position_and_alerts() {
        let job = parse_lpstat_jobs(ACTIVE, "Canon-G4010-series-42", false).unwrap();
        assert_eq!(job.state, TrackedState::Queued);
        assert_eq!(job.position, Some(2));
        assert_eq!(job.alerts, vec!["media-empty", "cover-open"]);
        assert_eq!(job.page, None);
    }

    #[test]
    fn completed_and_cancelled_are_distinguished() {
        let done = "Canon-7 elton 10 Thu\n\tStatus: job-completed-successfully\n";
        assert_eq!(
            parse_lpstat_jobs(done, "Canon-7", true).unwrap().state,
            TrackedState::Completed
        );
        let cancelled = "Canon-8 elton 10 Thu\n\tStatus: job-canceled-by-user\n";
        assert_eq!(
            parse_lpstat_jobs(cancelled, "Canon-8", true).unwrap().state,
            TrackedState::Cancelled
        );
        assert!(parse_lpstat_jobs(done, "Canon-9", true).is_none());
    }

    #[test]
    fn queue_lists_every_waiting_job() {
        let job = parse_lpstat_jobs(ACTIVE, "Canon-G4010-series-42", false).unwrap();
        assert_eq!(job.queue.len(), 2);
        assert_eq!(job.queue[0].position, 1);
        assert!(!job.queue[0].ours);
        assert_eq!(job.queue[0].state, TrackedState::Printing);
        assert_eq!(job.queue[1].position, 2);
        assert!(job.queue[1].ours);
        assert_eq!(job.queue[1].state, TrackedState::Queued);
    }

    #[test]
    fn held_job_is_not_printing() {
        let held = "Canon-7 elton 10 Thu\n\tStatus: job-held - Waiting for paper\n";
        let job = parse_lpstat_jobs(held, "Canon-7", false).unwrap();
        assert_eq!(job.state, TrackedState::Held);
        assert_eq!(job.message.as_deref(), Some("Waiting for paper"));
    }
}
