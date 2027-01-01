//! Histórico permanente de impressões guardado pelo sistema:
//! consulta os trabalhos já terminados da impressora escolhida
//! (nome do documento, horário, páginas, tamanho e resultado). A consulta
//! completa pede esses dados ao serviço de impressão; se ela não
//! responder, a lista simples da fila entra como reserva — campo
//! que nenhuma das duas informa fica vazio, nunca inventado.

use crate::printing::{run_command_with_timeout, PrintBackend};
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

/// Quantas impressões recentes o registro mostra.
pub(crate) const HISTORY_LIMIT: usize = 100;

/// Como uma impressão terminou, em linguagem simples.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HistoryResult {
    Completed,
    Cancelled,
    Aborted,
    Unknown,
}

/// Uma linha do histórico de impressão.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HistoryEntry {
    /// Nome do documento, quando o registro guarda.
    pub(crate) document: Option<String>,
    /// Horário já escrito para a tela (lista simples da fila).
    pub(crate) when_text: Option<String>,
    /// Horário em segundos desde 1970 (consulta completa):
    /// quem mostra formata no fuso e idioma da pessoa.
    pub(crate) when_epoch: Option<i64>,
    /// Páginas impressas, quando informadas.
    pub(crate) pages: Option<u32>,
    /// Tamanho do documento em bytes, quando informado.
    pub(crate) size_bytes: Option<u64>,
    /// Impressora que imprimiu, quando informada.
    pub(crate) printer: Option<String>,
    /// Cópias pedidas, quando informadas.
    pub(crate) copies: Option<u32>,
    /// Cor como o registro guarda (color/monochrome…).
    pub(crate) color: Option<String>,
    /// Frente e verso como o registro guarda (one-sided…).
    pub(crate) sides: Option<String>,
    /// Tempo imprimindo, em segundos, quando dá para saber.
    pub(crate) duration_secs: Option<i64>,
    pub(crate) result: HistoryResult,
}

/// Lê o histórico permanente da impressora, do mais recente para
/// o mais antigo. `Err(())` = não deu para consultar.
pub(crate) fn query_print_history(
    backend: &PrintBackend,
    printer: &str,
) -> Result<Vec<HistoryEntry>, ()> {
    if let Some(mut entries) = query_ipp_history(printer) {
        for entry in &mut entries {
            entry.printer.get_or_insert_with(|| printer.to_string());
        }
        return Ok(entries);
    }
    let lpstat = backend.lpstat.as_deref().ok_or(())?;
    let mut command = std::process::Command::new(lpstat);
    command
        .args(["-l", "-W", "completed", "-o", printer])
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .env("LC_MESSAGES", "C")
        .env("LANGUAGE", "C");
    let cancel = AtomicBool::new(false);
    let output =
        run_command_with_timeout(&mut command, Duration::from_secs(5), &cancel).map_err(|_| ())?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).to_lowercase();
        if stderr.contains("no entries") || stderr.contains("no destinations") {
            return Ok(Vec::new());
        }
        return Err(());
    }
    Ok(parse_lpstat_history(&String::from_utf8_lossy(
        &output.stdout,
    )))
}

/// Lista simples da fila (`lpstat -l -W completed`): cabeçalho
/// com trabalho, pessoa, tamanho e horário; linhas recuadas com
/// o desfecho. Título e páginas só entram quando a lista os
/// traz; sem eles, os campos ficam vazios.
pub(crate) fn parse_lpstat_history(text: &str) -> Vec<HistoryEntry> {
    let mut entries: Vec<HistoryEntry> = Vec::new();
    for line in text.lines() {
        if !line.starts_with(|c: char| c.is_whitespace()) {
            let mut parts = line.splitn(4, char::is_whitespace);
            let job = parts.next().unwrap_or("");
            // Cabeçalho de trabalho: identificador com hífen,
            // pessoa, tamanho e o horário no resto da linha.
            let rest: Vec<&str> = line.split_whitespace().collect();
            if job.contains('-') && rest.len() >= 4 {
                entries.push(HistoryEntry {
                    document: None,
                    when_text: Some(rest[3..].join(" ")),
                    when_epoch: None,
                    pages: None,
                    // Terceiro campo do cabeçalho é o tamanho.
                    size_bytes: rest[2].parse::<u64>().ok(),
                    printer: job
                        .rsplit_once('-')
                        .map(|(name, _)| name.to_string())
                        .filter(|name| !name.is_empty()),
                    copies: None,
                    color: None,
                    sides: None,
                    duration_secs: None,
                    result: HistoryResult::Completed,
                });
            }
            continue;
        }
        let Some(entry) = entries.last_mut() else {
            continue;
        };
        let trimmed = line.trim();
        if let Some(status) = trimmed.strip_prefix("Status:") {
            let lower = status.to_lowercase();
            entry.result = if lower.contains("cancel") {
                HistoryResult::Cancelled
            } else if lower.contains("abort") || lower.contains("error") {
                HistoryResult::Aborted
            } else {
                HistoryResult::Completed
            };
            entry.pages = extract_pages(&lower).or(entry.pages);
        } else if let Some((name, value)) = trimmed.split_once(':') {
            let value = value.trim();
            match name.trim().to_ascii_lowercase().as_str() {
                "title" | "document" | "job-name" | "name" if !value.is_empty() => {
                    entry.document = Some(value.to_string());
                }
                "size" | "job-k-octets" | "k-octets" => {
                    entry.size_bytes = value
                        .parse::<u64>()
                        .ok()
                        .map(|kib| kib.saturating_mul(1024))
                        .or(entry.size_bytes);
                }
                "pages"
                | "job-impressions-completed"
                | "impressions-completed"
                | "job-media-sheets-completed"
                | "media-sheets-completed" => {
                    entry.pages = value.parse::<u32>().ok().or(entry.pages);
                }
                "copies" => {
                    entry.copies = value.parse::<u32>().ok().or(entry.copies);
                }
                "color" | "print-color-mode" | "colormode" if !value.is_empty() => {
                    entry.color = Some(value.to_string());
                }
                "sides" | "duplex" if !value.is_empty() => {
                    entry.sides = Some(value.to_string());
                }
                "duration" | "duration-secs" | "time-taken" => {
                    entry.duration_secs = value.parse::<i64>().ok().or(entry.duration_secs);
                }
                _ => {}
            }
        }
    }
    // A lista vem do mais antigo para o mais recente.
    entries.reverse();
    entries.truncate(HISTORY_LIMIT);
    entries
}

fn extract_pages(lower: &str) -> Option<u32> {
    for marker in [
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
            if let Ok(pages) = digits.parse::<u32>() {
                return Some(pages);
            }
        }
    }
    None
}

// ---------- Consulta completa ao serviço de impressão ----------

/// Servidor do serviço de impressão: o configurado no ambiente
/// ou o desta máquina. Só nome e porta; caminho de soquete ou
/// endereço cifrado cai na lista simples da fila.
fn cups_server() -> Option<(String, u16)> {
    let configured = std::env::var("CUPS_SERVER").unwrap_or_default();
    let configured = configured.trim();
    if configured.is_empty() {
        return Some(("127.0.0.1".to_string(), 631));
    }
    if configured.starts_with('/') || configured.contains("://") {
        return None;
    }
    match configured.rsplit_once(':') {
        Some((host, port)) if !host.is_empty() => {
            Some((host.to_string(), port.parse::<u16>().ok()?))
        }
        _ => Some((configured.to_string(), 631)),
    }
}

pub(crate) fn percent_encode(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

pub(crate) fn push_ipp_attribute(request: &mut Vec<u8>, tag: u8, name: &str, value: &[u8]) {
    request.push(tag);
    request.extend_from_slice(&(name.len() as u16).to_be_bytes());
    request.extend_from_slice(name.as_bytes());
    request.extend_from_slice(&(value.len() as u16).to_be_bytes());
    request.extend_from_slice(value);
}

/// Pedido dos trabalhos terminados desta impressora, com nome,
/// horário, páginas, tamanho e desfecho de cada um.
fn build_history_request(printer: &str) -> Vec<u8> {
    let mut request = vec![1, 1, 0, 10, 0, 0, 0, 1, 1];
    push_ipp_attribute(&mut request, 0x47, "attributes-charset", b"utf-8");
    push_ipp_attribute(&mut request, 0x48, "attributes-natural-language", b"en");
    let uri = format!("ipp://localhost/printers/{}", percent_encode(printer));
    push_ipp_attribute(&mut request, 0x45, "printer-uri", uri.as_bytes());
    if let Ok(user) = std::env::var("USER") {
        if !user.is_empty() {
            push_ipp_attribute(&mut request, 0x42, "requesting-user-name", user.as_bytes());
        }
    }
    push_ipp_attribute(&mut request, 0x44, "which-jobs", b"completed");
    let wanted = [
        "job-name",
        "job-state",
        "job-state-reasons",
        "time-at-completed",
        "date-time-at-completed",
        "job-impressions-completed",
        "job-media-sheets-completed",
        "job-k-octets",
        "copies",
        "print-color-mode",
        "sides",
        "time-at-processing",
    ];
    for (index, name) in wanted.iter().enumerate() {
        // Valores seguintes do mesmo atributo vão sem nome.
        push_ipp_attribute(
            &mut request,
            0x44,
            if index == 0 {
                "requested-attributes"
            } else {
                ""
            },
            name.as_bytes(),
        );
    }
    push_ipp_attribute(
        &mut request,
        0x21,
        "limit",
        &(HISTORY_LIMIT as i32).to_be_bytes(),
    );
    request.push(3);
    request
}

fn query_ipp_history(printer: &str) -> Option<Vec<HistoryEntry>> {
    let payload = query_cups_ipp(printer, &build_history_request(printer))?;
    parse_ipp_history(&payload)
}

/// Consulta IPP ao serviço de impressão desta máquina (ou ao
/// servidor configurado), com tempo limite de conexão: fila que
/// não responde não segura o diálogo. Devolve o corpo IPP.
pub(crate) fn query_cups_ipp(printer: &str, body: &[u8]) -> Option<Vec<u8>> {
    let (host, port) = cups_server()?;
    let address = (host.as_str(), port).to_socket_addrs().ok()?.next()?;
    let mut stream = TcpStream::connect_timeout(&address, Duration::from_secs(2)).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .ok()?;
    let head = format!(
        "POST /printers/{} HTTP/1.1\r\nHost: {host}:{port}\r\n\
         Content-Type: application/ipp\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n",
        percent_encode(printer),
        body.len()
    );
    stream.write_all(head.as_bytes()).ok()?;
    stream.write_all(body).ok()?;
    let mut response = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let read = stream.read(&mut chunk).ok()?;
        if read == 0 {
            break;
        }
        response.extend_from_slice(&chunk[..read]);
        if response.len() > 8 * 1024 * 1024 {
            return None;
        }
    }
    http_payload(&response)
}

/// Corpo da resposta HTTP, com ou sem transferência em pedaços.
fn http_payload(response: &[u8]) -> Option<Vec<u8>> {
    let split = response
        .windows(4)
        .position(|window| window == b"\r\n\r\n")?;
    let head = String::from_utf8_lossy(&response[..split]).to_lowercase();
    if !head.starts_with("http/1.1 200") && !head.starts_with("http/1.0 200") {
        return None;
    }
    let body = &response[split + 4..];
    if !head.contains("transfer-encoding: chunked") {
        return Some(body.to_vec());
    }
    let mut out = Vec::new();
    let mut rest = body;
    loop {
        let line_end = rest.windows(2).position(|window| window == b"\r\n")?;
        let size_text = String::from_utf8_lossy(&rest[..line_end]);
        let size = usize::from_str_radix(size_text.trim(), 16).ok()?;
        rest = &rest[line_end + 2..];
        if size == 0 {
            return Some(out);
        }
        if rest.len() < size + 2 {
            return None;
        }
        out.extend_from_slice(&rest[..size]);
        rest = &rest[size + 2..];
    }
}

/// Lê a resposta: um grupo por trabalho terminado.
pub(crate) fn parse_ipp_history(payload: &[u8]) -> Option<Vec<HistoryEntry>> {
    if payload.len() < 8 {
        return None;
    }
    let status = u16::from_be_bytes([payload[2], payload[3]]);
    if status >= 0x0100 {
        return None;
    }
    let mut entries: Vec<HistoryEntry> = Vec::new();
    let mut current: Option<HistoryEntry> = None;
    let mut impressions: Option<u32> = None;
    let mut sheets: Option<u32> = None;
    let mut processing: Option<i64> = None;
    let mut completed: Option<i64> = None;
    let mut last_name = String::new();
    let mut index = 8usize;
    while index < payload.len() {
        let tag = payload[index];
        index += 1;
        if tag == 3 {
            break;
        }
        if tag < 0x10 {
            // Novo grupo: trabalho (2) começa uma linha nova.
            if let Some(mut entry) = current.take() {
                entry.pages = impressions.or(sheets);
                entry.duration_secs = match (processing, completed) {
                    (Some(start), Some(end)) if end >= start => Some(end - start),
                    _ => None,
                };
                entries.push(entry);
            }
            impressions = None;
            sheets = None;
            processing = None;
            completed = None;
            last_name.clear();
            if tag == 2 {
                current = Some(HistoryEntry {
                    document: None,
                    when_text: None,
                    when_epoch: None,
                    pages: None,
                    size_bytes: None,
                    printer: None,
                    copies: None,
                    color: None,
                    sides: None,
                    duration_secs: None,
                    result: HistoryResult::Unknown,
                });
            }
            continue;
        }
        let (name, value, next) = read_attribute(payload, index)?;
        index = next;
        if !name.is_empty() {
            last_name = name;
        }
        let Some(entry) = current.as_mut() else {
            continue;
        };
        match last_name.as_str() {
            "job-name" => {
                let text = String::from_utf8_lossy(&value).trim().to_string();
                if !text.is_empty() {
                    entry.document = Some(text);
                }
            }
            "job-state" => {
                entry.result = match read_integer(&value) {
                    Some(7) => HistoryResult::Cancelled,
                    Some(8) => HistoryResult::Aborted,
                    Some(9) => HistoryResult::Completed,
                    _ => HistoryResult::Unknown,
                };
            }
            "job-state-reasons" => {
                let reasons = String::from_utf8_lossy(&value).to_lowercase();
                if reasons.contains("cancel") {
                    entry.result = HistoryResult::Cancelled;
                } else if reasons.contains("abort") || reasons.contains("error") {
                    entry.result = HistoryResult::Aborted;
                }
            }
            "time-at-completed" => {
                if let Some(epoch) = read_integer(&value).filter(|epoch| *epoch > 0) {
                    entry.when_epoch = Some(i64::from(epoch));
                    completed = Some(i64::from(epoch));
                }
            }
            "date-time-at-completed" => {
                entry.when_text = format_ipp_datetime(&value).or(entry.when_text.take());
            }
            "job-impressions-completed" => {
                impressions = read_integer(&value).and_then(|pages| u32::try_from(pages).ok());
            }
            "job-media-sheets-completed" => {
                sheets = read_integer(&value).and_then(|pages| u32::try_from(pages).ok());
            }
            "job-k-octets" => {
                // Tamanho guardado em KiB; tela mostra em bytes.
                entry.size_bytes = read_integer(&value)
                    .and_then(|kib| u64::try_from(kib).ok())
                    .map(|kib| kib.saturating_mul(1024));
            }
            "copies" => {
                entry.copies = read_integer(&value).and_then(|n| u32::try_from(n).ok());
            }
            "print-color-mode" => {
                let text = String::from_utf8_lossy(&value).trim().to_string();
                if !text.is_empty() {
                    entry.color = Some(text);
                }
            }
            "sides" => {
                let text = String::from_utf8_lossy(&value).trim().to_string();
                if !text.is_empty() {
                    entry.sides = Some(text);
                }
            }
            "time-at-processing" => {
                processing = read_integer(&value)
                    .filter(|epoch| *epoch > 0)
                    .map(i64::from);
            }
            _ => {}
        }
    }
    if let Some(mut entry) = current.take() {
        entry.pages = impressions.or(sheets);
        entry.duration_secs = match (processing, completed) {
            (Some(start), Some(end)) if end >= start => Some(end - start),
            _ => None,
        };
        entries.push(entry);
    }
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.when_epoch.unwrap_or(0)));
    entries.truncate(HISTORY_LIMIT);
    Some(entries)
}

fn read_attribute(payload: &[u8], mut index: usize) -> Option<(String, Vec<u8>, usize)> {
    if index + 2 > payload.len() {
        return None;
    }
    let name_len = usize::from(u16::from_be_bytes([payload[index], payload[index + 1]]));
    index += 2;
    if index + name_len + 2 > payload.len() {
        return None;
    }
    let name = String::from_utf8_lossy(&payload[index..index + name_len]).into_owned();
    index += name_len;
    let value_len = usize::from(u16::from_be_bytes([payload[index], payload[index + 1]]));
    index += 2;
    if index + value_len > payload.len() {
        return None;
    }
    let value = payload[index..index + value_len].to_vec();
    Some((name, value, index + value_len))
}

fn read_integer(value: &[u8]) -> Option<i32> {
    let bytes: [u8; 4] = value.try_into().ok()?;
    Some(i32::from_be_bytes(bytes))
}

/// Data e hora do registro como veio, sem inventar fuso:
/// "01/01/2027 01:23".
fn format_ipp_datetime(value: &[u8]) -> Option<String> {
    if value.len() < 8 {
        return None;
    }
    let year = u16::from_be_bytes([value[0], value[1]]);
    let (month, day, hour, minute) = (value[2], value[3], value[4], value[5]);
    if year == 0 || !(1..=12).contains(&month) || day == 0 || day > 31 {
        return None;
    }
    Some(format!("{day:02}/{month:02}/{year} {hour:02}:{minute:02}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lpstat_history_reads_document_time_pages_and_result() {
        let text = "\
Canon-G4010-series-40 elton 12345 Thu 01 Jan 2027 00:10:00
\tTitle: apostila.pdf
\tStatus: job-completed-successfully
Canon-G4010-series-41 elton 1048576 Thu 01 Jan 2027 00:20:00
\tTitle: prova.pdf
\tPages: 6
\tCopies: 2
\tprint-color-mode: monochrome
\tSides: two-sided-long-edge
\tStatus: job-canceled-by-user
";
        let entries = parse_lpstat_history(text);
        assert_eq!(entries.len(), 2);
        // Mais recente primeiro.
        assert_eq!(entries[0].document.as_deref(), Some("prova.pdf"));
        assert_eq!(entries[0].pages, Some(6));
        assert_eq!(entries[0].size_bytes, Some(1_048_576));
        assert_eq!(entries[1].size_bytes, Some(12_345));
        assert_eq!(entries[0].copies, Some(2));
        assert_eq!(entries[0].color.as_deref(), Some("monochrome"));
        assert_eq!(entries[0].sides.as_deref(), Some("two-sided-long-edge"));
        assert_eq!(entries[0].printer.as_deref(), Some("Canon-G4010-series"));
        assert_eq!(entries[0].result, HistoryResult::Cancelled);
        assert!(entries[0]
            .when_text
            .as_deref()
            .unwrap()
            .contains("00:20:00"));
        assert_eq!(entries[1].result, HistoryResult::Completed);
        assert_eq!(entries[1].pages, None);
    }

    #[test]
    fn lpstat_history_without_title_keeps_fields_empty() {
        let text = "Canon-7 elton 10 Thu 01 Jan 2027 01:00:00\n\
                    \tStatus: job-aborted-by-system\n";
        let entries = parse_lpstat_history(text);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].document, None);
        assert_eq!(entries[0].result, HistoryResult::Aborted);
        assert!(parse_lpstat_history("").is_empty());
    }

    fn ipp_job(name: &str, state: i32, epoch: i32, pages: i32) -> Vec<u8> {
        let mut group = vec![2];
        push_ipp_attribute(&mut group, 0x42, "job-name", name.as_bytes());
        push_ipp_attribute(&mut group, 0x23, "job-state", &state.to_be_bytes());
        push_ipp_attribute(&mut group, 0x21, "time-at-completed", &epoch.to_be_bytes());
        push_ipp_attribute(
            &mut group,
            0x21,
            "job-impressions-completed",
            &pages.to_be_bytes(),
        );
        push_ipp_attribute(&mut group, 0x21, "job-k-octets", &1024i32.to_be_bytes());
        push_ipp_attribute(&mut group, 0x21, "copies", &3i32.to_be_bytes());
        push_ipp_attribute(&mut group, 0x44, "print-color-mode", b"color");
        push_ipp_attribute(&mut group, 0x44, "sides", b"one-sided");
        push_ipp_attribute(
            &mut group,
            0x21,
            "time-at-processing",
            &(epoch - 95).to_be_bytes(),
        );
        group
    }

    #[test]
    fn ipp_history_reads_jobs_newest_first() {
        let mut payload = vec![1, 1, 0, 0, 0, 0, 0, 1, 1];
        push_ipp_attribute(&mut payload, 0x47, "attributes-charset", b"utf-8");
        payload.extend(ipp_job("apostila.pdf", 9, 1_700_000_000, 12));
        payload.extend(ipp_job("prova.pdf", 7, 1_700_003_600, 0));
        payload.push(3);
        let entries = parse_ipp_history(&payload).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].document.as_deref(), Some("prova.pdf"));
        assert_eq!(entries[0].result, HistoryResult::Cancelled);
        assert_eq!(entries[0].pages, Some(0));
        assert_eq!(entries[1].pages, Some(12));
        assert_eq!(entries[1].when_epoch, Some(1_700_000_000));
        assert_eq!(entries[1].size_bytes, Some(1_048_576));
        assert_eq!(entries[1].copies, Some(3));
        assert_eq!(entries[1].color.as_deref(), Some("color"));
        assert_eq!(entries[1].sides.as_deref(), Some("one-sided"));
        assert_eq!(entries[1].duration_secs, Some(95));
    }

    #[test]
    fn ipp_history_rejects_error_status_and_garbage() {
        assert!(parse_ipp_history(&[1, 1, 4, 0, 0, 0, 0, 1, 3]).is_none());
        assert!(parse_ipp_history(&[1, 1]).is_none());
        assert!(parse_ipp_history(&[]).is_none());
    }

    #[test]
    fn history_request_asks_completed_jobs_with_details() {
        let request = build_history_request("Canon G4010");
        let text = String::from_utf8_lossy(&request);
        assert!(text.contains("which-jobs"));
        assert!(text.contains("completed"));
        assert!(text.contains("job-name"));
        assert!(text.contains("job-impressions-completed"));
        assert!(text.contains("job-k-octets"));
        assert!(text.contains("print-color-mode"));
        assert!(text.contains("time-at-processing"));
        assert!(text.contains("ipp://localhost/printers/Canon%20G4010"));
    }
}
