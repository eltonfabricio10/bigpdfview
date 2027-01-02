//! Pré-carga das opções de impressão.
//!
//! Pedido do usuário: ao abrir a tela de impressão o combo de
//! tamanhos de página dava uma mexida, porque nascia com o
//! catálogo genérico e só depois a sonda trocava pela lista da
//! impressora. O ideal dele: pré-carregar as opções antes de o
//! GTK montar o widget e já abrir pronto.
//!
//! Como funciona: ao abrir um documento, a descoberta de
//! impressoras e o anúncio da impressora inicial (última usada
//! ou padrão) rodam em segundo plano e ficam guardados na
//! sessão. Ao abrir o diálogo, `snapshot` lê o guardado ANTES
//! de montar qualquer widget — destino, papel, frente e verso
//! e opções nascem com a lista final. Guardado vencido também
//! serve para nascer pronto: a conferência roda em segundo
//! plano e só mexe na tela se algo realmente mudou (as
//! reconstruções iguais são ignoradas no diálogo).

use crate::printing::{
    cached_printer_announcement, cached_printers, discover_printers_async,
    last_known_printer_announcement, last_known_printers, printer_announcement,
    remember_printer_announcement, PrintBackend, PrinterAnnouncement, PrinterInfo,
};
use std::sync::atomic::{AtomicBool, Ordering};

/// O que já se sabe antes de montar o diálogo: lista de
/// impressoras, impressora inicial e o anúncio dela.
pub(crate) struct PreloadedPrintOptions {
    /// `None` = nunca descoberto nesta sessão (diálogo nasce
    /// "Procurando…" como antes); `Some` = lista conhecida,
    /// fresca ou vencida.
    pub(crate) printers: Option<Vec<PrinterInfo>>,
    pub(crate) printers_fresh: bool,
    /// Última usada, senão a padrão, senão a primeira.
    pub(crate) initial_printer: Option<String>,
    pub(crate) announcement: Option<PrinterAnnouncement>,
    pub(crate) announcement_fresh: bool,
}

/// Impressora inicial do diálogo: a última usada se ela ainda
/// existe, senão a padrão do sistema, senão a primeira.
pub(crate) fn choose_initial_printer(
    printers: &[PrinterInfo],
    last_printer: Option<&str>,
) -> Option<String> {
    if let Some(last) = last_printer.filter(|last| printers.iter().any(|p| p.name == *last)) {
        return Some(last.to_string());
    }
    printers
        .iter()
        .find(|printer| printer.is_default)
        .or_else(|| printers.first())
        .map(|printer| printer.name.clone())
}

/// Lê o guardado da sessão sem sondar nada: é o que o diálogo
/// usa para nascer pronto. Vencido entra igual (a conferência
/// em segundo plano corrige se tiver mudado).
pub(crate) fn snapshot(last_printer: Option<&str>) -> PreloadedPrintOptions {
    let fresh_printers = cached_printers();
    let printers_fresh = fresh_printers.is_some();
    let printers = fresh_printers.or_else(last_known_printers);
    let initial_printer = printers
        .as_deref()
        .and_then(|printers| choose_initial_printer(printers, last_printer));
    let (announcement, announcement_fresh) = match &initial_printer {
        Some(printer) => match cached_printer_announcement(printer) {
            Some(announcement) => (announcement, true),
            None => (last_known_printer_announcement(printer), false),
        },
        None => (None, false),
    };
    PreloadedPrintOptions {
        printers,
        printers_fresh,
        initial_printer,
        announcement,
        announcement_fresh,
    }
}

/// Uma pré-carga por vez: abrir vários documentos (restauração
/// de sessão) não dispara várias sondas iguais.
static PRELOADING: AtomicBool = AtomicBool::new(false);

/// Pré-carrega em segundo plano, sem travar quem chama:
/// descoberta de impressoras e anúncio da inicial, guardados
/// na sessão para o diálogo nascer pronto. Já fresco, não
/// sonda nada de novo.
pub(crate) fn preload_in_background(backend: PrintBackend, last_printer: Option<String>) {
    if !backend.cups_available() {
        return;
    }
    let known = snapshot(last_printer.as_deref());
    if known.printers_fresh && (known.initial_printer.is_none() || known.announcement_fresh) {
        return;
    }
    if PRELOADING.swap(true, Ordering::SeqCst) {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("bigpdfview-print-preload".into())
        .spawn(move || {
            let discovery = discover_printers_async(backend.clone(), false, None);
            if let Ok(Ok(printers)) = discovery.recv() {
                if let Some(printer) = choose_initial_printer(&printers, last_printer.as_deref()) {
                    if cached_printer_announcement(&printer).is_none() {
                        let announcement = printer_announcement(&backend, &printer);
                        remember_printer_announcement(&printer, announcement);
                    }
                }
            }
            PRELOADING.store(false, Ordering::SeqCst);
        });
    if spawned.is_err() {
        PRELOADING.store(false, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::choose_initial_printer;
    use crate::printing::PrinterInfo;

    fn printer(name: &str, is_default: bool) -> PrinterInfo {
        PrinterInfo {
            name: name.to_string(),
            is_default,
        }
    }

    #[test]
    fn initial_printer_is_last_used_then_default_then_first() {
        let printers = [printer("Canon", true), printer("Epson", false)];
        assert_eq!(
            choose_initial_printer(&printers, Some("Epson")).as_deref(),
            Some("Epson")
        );
        // Última usada que sumiu: cai na padrão, sem inventar.
        assert_eq!(
            choose_initial_printer(&printers, Some("Sumiu")).as_deref(),
            Some("Canon")
        );
        assert_eq!(
            choose_initial_printer(&printers, None).as_deref(),
            Some("Canon")
        );
        let no_default = [printer("Epson", false), printer("Canon", false)];
        assert_eq!(
            choose_initial_printer(&no_default, None).as_deref(),
            Some("Epson")
        );
        assert_eq!(choose_initial_printer(&[], Some("Canon")), None);
    }
}
