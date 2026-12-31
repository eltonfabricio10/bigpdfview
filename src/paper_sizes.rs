//! Formatos de papel: catálogo conhecido com dimensões e
//! leitura dos formatos que cada impressora anuncia. A lista
//! da aba Página vem da fila selecionada — cada impressora
//! suporta formatos diferentes e a lista costuma ser maior
//! que os cinco clássicos. Nome conhecido ganha rótulo
//! simples traduzido; o resto aparece como anunciado, com as
//! dimensões lidas do próprio nome quando ele as traz
//! (`iso_a4_210x297mm`, `na_letter_8.5x11in`).

use std::borrow::Cow;

use crate::i18n::tr;
use crate::printer_options::PrinterOption;
use crate::printing::PaperSize;

const MM: f64 = 72.0 / 25.4;
const IN: f64 = 72.0;

const fn paper(name: &'static str, media: &'static str, w: f64, h: f64) -> PaperSize {
    PaperSize {
        name: Cow::Borrowed(name),
        media: Cow::Borrowed(media),
        width_points: w,
        height_points: h,
    }
}

/// Catálogo conhecido: nome simples, nome que o CUPS entende
/// e dimensões. Serve de fonte de dimensões para o formato
/// anunciado e de lista quando não há impressora (salvar
/// como PDF) ou a fila não anuncia formatos.
pub const KNOWN_PAPERS: &[PaperSize] = &[
    paper("A4", "A4", 210.0 * MM, 297.0 * MM),
    paper("Letter", "Letter", 8.5 * IN, 11.0 * IN),
    paper("Legal", "Legal", 8.5 * IN, 14.0 * IN),
    paper("A5", "A5", 148.0 * MM, 210.0 * MM),
    paper("A3", "A3", 297.0 * MM, 420.0 * MM),
    paper("A6", "A6", 105.0 * MM, 148.0 * MM),
    paper("A2", "A2", 420.0 * MM, 594.0 * MM),
    paper("A1", "A1", 594.0 * MM, 841.0 * MM),
    paper("A0", "A0", 841.0 * MM, 1189.0 * MM),
    paper("B5", "B5", 176.0 * MM, 250.0 * MM),
    paper("B4", "B4", 250.0 * MM, 353.0 * MM),
    paper("B6", "B6", 125.0 * MM, 176.0 * MM),
    paper("Executive", "Executive", 7.25 * IN, 10.5 * IN),
    paper("Tabloid", "Tabloid", 11.0 * IN, 17.0 * IN),
    paper("Ledger", "Ledger", 17.0 * IN, 11.0 * IN),
    paper("Statement", "Statement", 5.5 * IN, 8.5 * IN),
    paper("Folio", "Folio", 8.5 * IN, 13.0 * IN),
    paper("Quarto", "Quarto", 8.5 * IN, 10.83 * IN),
    paper("Government Letter", "GovernmentLetter", 8.0 * IN, 10.5 * IN),
    paper("Government Legal", "GovernmentLegal", 8.5 * IN, 13.0 * IN),
    paper("4 x 6 in", "4x6", 4.0 * IN, 6.0 * IN),
    paper("5 x 7 in", "5x7", 5.0 * IN, 7.0 * IN),
    paper("8 x 10 in", "8x10", 8.0 * IN, 10.0 * IN),
    paper("Hagaki", "Hagaki", 100.0 * MM, 148.0 * MM),
    paper("Envelope DL", "EnvDL", 110.0 * MM, 220.0 * MM),
    paper("Envelope C5", "EnvC5", 162.0 * MM, 229.0 * MM),
    paper("Envelope C6", "EnvC6", 114.0 * MM, 162.0 * MM),
    paper("Envelope Monarch", "EnvMonarch", 3.875 * IN, 7.5 * IN),
    paper("Envelope 10", "Env10", 4.125 * IN, 9.5 * IN),
    paper("Envelope 9", "Env9", 3.875 * IN, 8.875 * IN),
    paper("Envelope B5", "EnvB5", 176.0 * MM, 250.0 * MM),
    paper("Envelope B4", "EnvB4", 250.0 * MM, 353.0 * MM),
    paper("JIS B5", "JISB5", 182.0 * MM, 257.0 * MM),
    paper("JIS B4", "JISB4", 257.0 * MM, 364.0 * MM),
    paper("JIS B6", "JISB6", 128.0 * MM, 182.0 * MM),
    paper("Super B", "SuperB", 13.0 * IN, 19.0 * IN),
    paper("Arch A", "ARCHA", 9.0 * IN, 12.0 * IN),
    paper("Arch B", "ARCHB", 12.0 * IN, 18.0 * IN),
    paper("Arch C", "ARCHC", 18.0 * IN, 24.0 * IN),
    paper("Arch D", "ARCHD", 24.0 * IN, 36.0 * IN),
    paper("Arch E", "ARCHE", 36.0 * IN, 48.0 * IN),
];

fn normalized(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect()
}

/// Dimensões embutidas no nome anunciado IPP:
/// `iso_a4_210x297mm`, `na_letter_8.5x11in`,
/// `custom_100x150mm`, `oe_photo-l_3.5x5in`.
fn dimensions_in_name(media: &str) -> Option<(f64, f64)> {
    let lower = media.to_ascii_lowercase();
    for (suffix, factor) in [("mm", MM), ("in", IN)] {
        let Some(stripped) = lower.strip_suffix(suffix) else {
            continue;
        };
        let tail = stripped.rsplit('_').next().unwrap_or(stripped);
        let Some((w, h)) = tail.split_once('x') else {
            continue;
        };
        let (Ok(w), Ok(h)) = (w.parse::<f64>(), h.parse::<f64>()) else {
            continue;
        };
        if w > 0.0 && h > 0.0 {
            return Some((w * factor, h * factor));
        }
    }
    None
}

/// Nome simples a partir do anunciado: tira prefixo IPP
/// (`iso_`, `na_`, `oe_`, `jpn_`, `asme_`, `custom_`) e o
/// sufixo de dimensões, e casa com o catálogo quando dá.
fn simple_name(media: &str) -> String {
    let mut base = media;
    for prefix in ["iso_", "na_", "oe_", "jpn_", "asme_", "custom_", "prc_"] {
        if let Some(rest) = base.to_ascii_lowercase().strip_prefix(prefix) {
            base = &base[base.len() - rest.len()..];
            break;
        }
    }
    // Sufixo _210x297mm / _8.5x11in fora do nome simples.
    if dimensions_in_name(media).is_some() {
        if let Some((head, _)) = base.rsplit_once('_') {
            base = head;
        }
    }
    if let Some(known) = KNOWN_PAPERS.iter().find(|known| {
        normalized(&known.media) == normalized(base) || normalized(&known.name) == normalized(base)
    }) {
        return known.name.to_string();
    }
    // Envelope IPP: iso_c5_162x229mm, iso_dl_110x220mm.
    let upper = base.to_ascii_uppercase();
    if matches!(upper.as_str(), "C5" | "C6" | "DL" | "B4" | "B5") {
        return format!("Envelope {upper}");
    }
    base.replace(['_', '-'], " ")
}

/// Um formato anunciado vira papel utilizável: nome simples,
/// nome exato da fila para o envio e dimensões do catálogo
/// ou do próprio nome. Sem dimensão conhecida, A4 de
/// referência para a prévia — o envio continua com o nome
/// exato que a impressora anunciou.
pub fn paper_from_media(media: &str) -> PaperSize {
    let name = simple_name(media);
    let known = KNOWN_PAPERS
        .iter()
        .find(|known| normalized(&known.name) == normalized(&name));
    let (width_points, height_points) = dimensions_in_name(media)
        .or_else(|| known.map(|known| (known.width_points, known.height_points)))
        .unwrap_or((210.0 * MM, 297.0 * MM));
    PaperSize {
        name: Cow::Owned(name),
        media: Cow::Owned(media.to_string()),
        width_points,
        height_points,
    }
}

/// Rótulo do formato na tela: conhecido traduzido, resto
/// como o nome simples anunciado.
pub fn paper_label(paper: &PaperSize) -> String {
    match paper.name.as_ref() {
        "Letter" => tr("Letter"),
        "Legal" => tr("Legal"),
        "Executive" => tr("Executive"),
        "Tabloid" => tr("Tabloid"),
        "Statement" => tr("Statement"),
        "Government Letter" => tr("Government Letter"),
        "Government Legal" => tr("Government Legal"),
        "Envelope DL" => tr("Envelope DL"),
        "Envelope C5" => tr("Envelope C5"),
        "Envelope C6" => tr("Envelope C6"),
        "Envelope Monarch" => tr("Envelope Monarch"),
        "Envelope 10" => tr("Envelope 10"),
        "Envelope 9" => tr("Envelope 9"),
        "Envelope B5" => tr("Envelope B5"),
        "Envelope B4" => tr("Envelope B4"),
        _ => paper.name.to_string(),
    }
}

/// Formatos que a impressora anuncia (opção PageSize/media
/// do `lpoptions -l`), todos, na ordem anunciada, com o
/// padrão da fila. `None` = a fila não anunciou formatos.
pub fn announced_papers(options: &[PrinterOption]) -> Option<(Vec<PaperSize>, String)> {
    let option = options.iter().find(|option| {
        matches!(normalized(&option.name).as_str(), "pagesize" | "media")
            && !option.values.is_empty()
    })?;
    let mut papers: Vec<PaperSize> = Vec::new();
    for value in &option.values {
        if !papers.iter().any(|paper| paper.media.as_ref() == value) {
            papers.push(paper_from_media(value));
        }
    }
    Some((papers, option.default.clone()))
}

/// Escolha ao (re)montar a lista de uma fila: lembrado dela
/// se ela ainda oferece, senão o padrão anunciado, senão
/// A4 se houver, senão o primeiro formato.
pub fn choose_paper<'a>(
    papers: &'a [PaperSize],
    remembered: Option<&str>,
    announced_default: Option<&str>,
) -> Option<&'a PaperSize> {
    let find = |wanted: &str| {
        papers.iter().find(|paper| {
            paper.media.eq_ignore_ascii_case(wanted)
                || normalized(&paper.name) == normalized(wanted)
                || normalized(&paper.media) == normalized(wanted)
        })
    };
    remembered
        .and_then(find)
        .or_else(|| announced_default.and_then(find))
        .or_else(|| find("A4"))
        .or_else(|| papers.first())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::printer_options::parse_printer_options;

    #[test]
    fn two_queues_announce_different_paper_lists() {
        // Fila PPD clássica e fila IPP: listas diferentes,
        // todas inteiras, padrão de cada uma.
        let ppd = parse_printer_options(
            "PageSize/Media Size: *A4 Letter Legal A5 A3 Executive Tabloid EnvDL\n",
        );
        let (papers, default) = announced_papers(&ppd).expect("ppd papers");
        assert_eq!(papers.len(), 8);
        assert_eq!(default, "A4");
        assert_eq!(papers[5].name, "Executive");
        assert_eq!(papers[7].name, "Envelope DL");

        let ipp = parse_printer_options(
            "media/Media: iso_a4_210x297mm *na_letter_8.5x11in \
             na_legal_8.5x14in iso_a5_148x210mm oe_photo-4x6_4x6in \
             iso_dl_110x220mm custom_100x150mm\n",
        );
        let (papers, default) = announced_papers(&ipp).expect("ipp papers");
        assert_eq!(papers.len(), 7);
        assert_eq!(default, "na_letter_8.5x11in");
        // Nome simples e dimensões de cada um; o envio usa o
        // nome exato anunciado.
        assert_eq!(papers[0].name, "A4");
        assert!((papers[0].width_points - 210.0 * MM).abs() < 0.01);
        assert_eq!(papers[1].name, "Letter");
        assert_eq!(papers[1].media, "na_letter_8.5x11in");
        assert!((papers[1].height_points - 11.0 * IN).abs() < 0.01);
        assert_eq!(papers[5].name, "Envelope DL");
        assert!((papers[6].width_points - 100.0 * MM).abs() < 0.01);
        // Lembrado da fila vence o padrão; lembrado que a
        // fila não oferece mais cai no padrão dela.
        assert_eq!(
            choose_paper(&papers, Some("iso_a5_148x210mm"), Some(&default))
                .map(|paper| paper.name.as_ref()),
            Some("A5")
        );
        assert_eq!(
            choose_paper(&papers, Some("A3"), Some(&default)).map(|paper| paper.name.as_ref()),
            Some("Letter")
        );
    }

    #[test]
    fn known_catalog_covers_more_than_the_classic_five() {
        assert!(KNOWN_PAPERS.len() > 30);
        for media in ["A6", "B5", "Executive", "Tabloid", "EnvDL", "Hagaki"] {
            let paper = paper_from_media(media);
            assert!(paper.width_points > 0.0 && paper.height_points > 0.0);
        }
        // Desconhecido sem dimensão: nome como anunciado,
        // prévia em A4, envio com o nome exato.
        let paper = paper_from_media("FormatoDaCasa");
        assert_eq!(paper.media, "FormatoDaCasa");
        assert!((paper.width_points - 210.0 * MM).abs() < 0.01);
    }
}
