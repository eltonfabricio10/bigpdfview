//! Formatos de papel: catálogo conhecido com dimensões e
//! leitura dos formatos que cada impressora anuncia. A lista
//! da aba Página vem da fila selecionada — cada impressora
//! suporta formatos diferentes e a lista costuma ser maior
//! que os cinco clássicos. Nome conhecido ganha rótulo
//! simples traduzido; o resto aparece como anunciado, com as
//! dimensões lidas do próprio nome quando ele as traz
//! (`iso_a4_210x297mm`, `na_letter_8.5x11in`).

use std::borrow::Cow;

use crate::i18n::{tr, trf};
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

/// Variante sem borda anunciada: `A4.Borderless`,
/// `iso_a4-borderless_210x297mm`, `Letter (Borderless)`.
pub fn is_borderless_media(media: &str) -> bool {
    normalized(media).contains("borderless")
}

pub fn is_borderless_paper(paper: &PaperSize) -> bool {
    is_borderless_media(&paper.media) || is_borderless_media(&paper.name)
}

/// Nome anunciado sem o marcador sem borda, para achar o
/// formato base e as dimensões dele.
fn without_borderless(media: &str) -> String {
    let lower = media.to_ascii_lowercase();
    let Some(start) = lower.find("borderless") else {
        return media.trim().to_string();
    };
    let mut head = media[..start].trim_end_matches(['.', '_', '-', ' ', '(']);
    if head.is_empty() {
        head = "";
    }
    let tail = media[start + "borderless".len()..].trim_start_matches(['.', '_', '-', ' ', ')']);
    match (head.is_empty(), tail.is_empty()) {
        (true, _) => tail.to_string(),
        (_, true) => head.to_string(),
        // IPP: iso_a4-borderless_210x297mm -> iso_a4_210x297mm.
        _ => format!("{head}_{tail}"),
    }
}

/// Nome simples a partir do anunciado: tira prefixo IPP
/// (`iso_`, `na_`, `oe_`, `jpn_`, `asme_`, `custom_`) e o
/// sufixo de dimensões, e casa com o catálogo quando dá.
fn simple_name(media: &str) -> String {
    if is_borderless_media(media) {
        return format!("{} Borderless", simple_name(&without_borderless(media)));
    }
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

/// Formato personalizado anunciado como modelo, sem medida:
/// `Custom.WIDTHxHEIGHT` (PPD/CUPS) e variantes com unidade
/// ou separador IPP. Quem escolhe digita largura e altura.
pub fn is_custom_paper_template(media: &str) -> bool {
    let lower = media.trim().to_ascii_lowercase();
    lower.starts_with("custom") && lower.contains("width") && lower.contains("height")
}

/// Personalizado em qualquer forma: modelo aguardando medida
/// ou medida concreta já embutida no nome anunciado/lembrado
/// (`Custom.100x150mm`, `custom_100x150mm`).
pub fn is_custom_paper(media: &str) -> bool {
    is_custom_paper_template(media)
        || media.trim().eq_ignore_ascii_case("custom")
        || custom_paper_dimensions(media).is_some()
}

/// Medida concreta de um personalizado, em milímetros.
/// Sem unidade depois de `Custom.` a sintaxe do CUPS lê
/// pontos; com unidade, ela manda. Modelo com WIDTH/HEIGHT
/// não tem medida e devolve `None`.
pub fn custom_paper_dimensions(media: &str) -> Option<(f64, f64)> {
    let stripped = without_borderless(media);
    let media = stripped.trim();
    let lower = media.to_ascii_lowercase();
    let rest = lower.strip_prefix("custom")?;
    let rest = rest.strip_prefix(['.', '_', '-']).unwrap_or(rest);
    if rest.contains("width") || rest.contains("height") {
        return None;
    }
    let (width, height) = rest.split_once('x')?;
    let (height, factor_mm) = if let Some(height) = height.strip_suffix("mm") {
        (height, 1.0)
    } else if let Some(height) = height.strip_suffix("cm") {
        (height, 10.0)
    } else if let Some(height) = height.strip_suffix("in") {
        (height, 25.4)
    } else if let Some(height) = height.strip_suffix("pt") {
        (height, 25.4 / 72.0)
    } else if media.starts_with("Custom.") || lower.starts_with("custom.") {
        (height, 25.4 / 72.0)
    } else {
        return None;
    };
    let width = width.parse::<f64>().ok()? * factor_mm;
    let height = height.parse::<f64>().ok()? * factor_mm;
    (width > 0.0 && height > 0.0).then_some((width, height))
}

fn format_dimension(value: f64) -> String {
    let rounded = (value * 10.0).round() / 10.0;
    if (rounded.fract()).abs() < f64::EPSILON {
        format!("{rounded:.0}")
    } else {
        format!("{rounded:.1}")
    }
}

/// Papel personalizado pronto para prévia e envio a partir do
/// nome anunciado e da medida digitada em milímetros. O
/// modelo `Custom.WIDTHxHEIGHT` vira `Custom.<largura>x
/// <altura>mm` (sintaxe customizada do CUPS); modelo com
/// unidade anunciada mantém a unidade dela.
pub fn custom_paper(template: &str, width_mm: f64, height_mm: f64) -> PaperSize {
    let width_mm = if width_mm.is_finite() {
        width_mm.clamp(10.0, 2000.0)
    } else {
        210.0
    };
    let height_mm = if height_mm.is_finite() {
        height_mm.clamp(10.0, 2000.0)
    } else {
        297.0
    };
    let lower = without_borderless(template).to_ascii_lowercase();
    let mut media = if is_custom_paper_template(template) {
        let (width, height) = if lower.ends_with("in") {
            (width_mm / 25.4, height_mm / 25.4)
        } else if lower.ends_with("cm") {
            (width_mm / 10.0, height_mm / 10.0)
        } else if lower.ends_with("pt") {
            (width_mm * MM, height_mm * MM)
        } else {
            (width_mm, height_mm)
        };
        let mut media = template.trim().to_string();
        // Troca sem depender da caixa dos marcadores.
        for (placeholder, value) in [
            ("WIDTH", format_dimension(width)),
            ("HEIGHT", format_dimension(height)),
        ] {
            if let Some(start) = media.to_ascii_uppercase().find(placeholder) {
                media.replace_range(start..start + placeholder.len(), &value);
            }
        }
        if !(lower.ends_with("mm")
            || lower.ends_with("cm")
            || lower.ends_with("in")
            || lower.ends_with("pt"))
        {
            // Unidade antes do marcador sem borda:
            // Custom.100x150mm.Borderless, nunca ...Borderlessmm.
            if let Some(start) = media.to_ascii_lowercase().find("borderless") {
                let insert = media[..start].trim_end_matches(['.', '_', '-', ' ']).len();
                media.insert_str(insert, "mm");
            } else {
                media.push_str("mm");
            }
        }
        media
    } else if let Some((_, _)) = custom_paper_dimensions(template) {
        // Medida editada sobre um nome concreto anunciado:
        // mantém prefixo e unidade, troca só os números.
        let separator = if template.contains('_') { '_' } else { '.' };
        let suffix = ["mm", "cm", "in", "pt"]
            .into_iter()
            .find(|suffix| lower.ends_with(suffix))
            .unwrap_or("mm");
        let (width, height) = match suffix {
            "cm" => (width_mm / 10.0, height_mm / 10.0),
            "in" => (width_mm / 25.4, height_mm / 25.4),
            "pt" => (width_mm * MM, height_mm * MM),
            _ => (width_mm, height_mm),
        };
        format!(
            "Custom{separator}{}x{}{suffix}",
            format_dimension(width),
            format_dimension(height)
        )
    } else {
        format!(
            "Custom.{}x{}mm",
            format_dimension(width_mm),
            format_dimension(height_mm)
        )
    };
    if is_borderless_media(template) && !is_borderless_media(&media) {
        media.push_str(".Borderless");
    }
    PaperSize {
        name: if is_borderless_media(template) {
            Cow::Borrowed("Custom Borderless")
        } else {
            Cow::Borrowed("Custom")
        },
        media: Cow::Owned(media),
        width_points: width_mm * MM,
        height_points: height_mm * MM,
    }
}

/// Um formato anunciado vira papel utilizável: nome simples,
/// nome exato da fila para o envio e dimensões do catálogo
/// ou do próprio nome. Sem dimensão conhecida, A4 de
/// referência para a prévia — o envio continua com o nome
/// exato que a impressora anunciou.
pub fn paper_from_media(media: &str) -> PaperSize {
    if is_custom_paper(media) {
        let (width_mm, height_mm) = custom_paper_dimensions(media).unwrap_or((210.0, 297.0));
        return PaperSize {
            name: if is_borderless_media(media) {
                Cow::Borrowed("Custom Borderless")
            } else {
                Cow::Borrowed("Custom")
            },
            media: Cow::Owned(media.trim().to_string()),
            width_points: width_mm * MM,
            height_points: height_mm * MM,
        };
    }
    let name = simple_name(media);
    let base_name = name.strip_suffix(" Borderless").unwrap_or(&name);
    let known = KNOWN_PAPERS
        .iter()
        .find(|known| normalized(&known.name) == normalized(base_name));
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

/// Unidade de polegada no idioma da tela: o nome interno e o
/// nome enviado à impressora continuam com `in`, mas o rótulo
/// em português mostra `pol` (e o equivalente nos demais
/// idiomas). Vale para o catálogo (`4 x 6 in`) e para formato
/// anunciado com a medida no nome (`13x19in`).
fn inch_label(name: &str) -> Option<String> {
    let lower = name.to_ascii_lowercase();
    let size = ["inches", "inch", "in"]
        .into_iter()
        .find_map(|unit| lower.strip_suffix(unit))
        .map(|size| &name[..size.len()])?;
    let size = size.trim_end();
    // Só é unidade quando vem depois de uma medida; palavra
    // terminada em "in" não vira polegada.
    size.chars()
        .last()
        .is_some_and(|last| last.is_ascii_digit())
        .then(|| trf("{size} in", &[("size", size.to_string())]))
}

/// Rótulo do formato na tela: conhecido traduzido, resto
/// como o nome simples anunciado.
pub fn paper_label(paper: &PaperSize) -> String {
    if let Some(base) = paper.name.strip_suffix(" Borderless") {
        let base_paper = PaperSize {
            name: Cow::Owned(base.to_string()),
            media: Cow::Borrowed(""),
            width_points: paper.width_points,
            height_points: paper.height_points,
        };
        return trf("{paper} borderless", &[("paper", paper_label(&base_paper))]);
    }
    match paper.name.as_ref() {
        "Custom" => tr("Custom"),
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
        _ => inch_label(&paper.name).unwrap_or_else(|| paper.name.to_string()),
    }
}

/// Formatos que a impressora anuncia (opção PageSize/media
/// do `lpoptions -l`), todos, com o padrão da fila. A ordem
/// anunciada manda, mas variante sem borda agrupa logo
/// depois do formato base dela (normal antes de sem borda),
/// em vez de ficar espalhada no fim da lista. `None` = a
/// fila não anunciou formatos.
pub fn announced_papers(options: &[PrinterOption]) -> Option<(Vec<PaperSize>, String)> {
    let option = options.iter().find(|option| {
        matches!(normalized(&option.name).as_str(), "pagesize" | "media")
            && !option.values.is_empty()
    })?;
    let mut groups: Vec<(String, Vec<PaperSize>)> = Vec::new();
    for value in &option.values {
        if groups
            .iter()
            .flat_map(|(_, papers)| papers)
            .any(|paper| paper.media.as_ref() == value)
        {
            continue;
        }
        let paper = paper_from_media(value);
        let base = paper
            .name
            .strip_suffix(" Borderless")
            .unwrap_or(&paper.name);
        let key = format!(
            "{}|{:.0}x{:.0}",
            normalized(base),
            paper.width_points,
            paper.height_points
        );
        match groups.iter_mut().find(|(group_key, _)| *group_key == key) {
            Some((_, papers)) => papers.push(paper),
            None => groups.push((key, vec![paper])),
        }
    }
    let mut papers: Vec<PaperSize> = Vec::new();
    for (_, mut group) in groups {
        group.sort_by_key(is_borderless_paper);
        papers.extend(group);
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
                // Medida personalizada lembrada casa com o
                // modelo que a fila anuncia: a medida mora nos
                // campos, o modelo é a entrada da lista.
                || (is_custom_paper(wanted) && is_custom_paper(&paper.media))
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
    fn custom_template_becomes_simple_name_with_typed_size() {
        // O modelo da captura: nome simples, sem medida até
        // digitar; prévia de referência em A4.
        let announced =
            parse_printer_options("PageSize/Media Size: *A4 Letter Custom.WIDTHxHEIGHT\n");
        let (papers, default) = announced_papers(&announced).expect("papers");
        assert_eq!(default, "A4");
        assert_eq!(papers[2].name, "Custom");
        assert_eq!(papers[2].media, "Custom.WIDTHxHEIGHT");
        assert!(is_custom_paper_template(&papers[2].media));
        assert_eq!(custom_paper_dimensions(&papers[2].media), None);

        // Digitado 100×150 mm: envio na sintaxe do CUPS e
        // dimensões da prévia na medida certa.
        let paper = custom_paper(&papers[2].media, 100.0, 150.0);
        assert_eq!(paper.name, "Custom");
        assert_eq!(paper.media, "Custom.100x150mm");
        assert!((paper.width_points - 100.0 * MM).abs() < 0.01);
        assert!((paper.height_points - 150.0 * MM).abs() < 0.01);
        assert_eq!(custom_paper_dimensions(&paper.media), Some((100.0, 150.0)));

        // Lembrado concreto casa com o modelo anunciado da
        // fila (memória por impressora), e unidade anunciada
        // é mantida no envio.
        assert_eq!(
            choose_paper(&papers, Some("Custom.100x150mm"), Some(&default))
                .map(|paper| paper.media.as_ref()),
            Some("Custom.WIDTHxHEIGHT")
        );
        assert_eq!(
            custom_paper("Custom.WIDTHxHEIGHTin", 101.6, 152.4).media,
            "Custom.4x6in"
        );
        let (width, height) = custom_paper_dimensions("Custom.288x432").expect("points");
        assert!((width - 101.6).abs() < 0.01 && (height - 152.4).abs() < 0.01);
    }

    #[test]
    fn borderless_variants_group_after_their_base_paper() {
        // Sem borda espalhado no fim, como as filas anunciam:
        // agrupa logo depois do base, normal antes.
        let announced = parse_printer_options(
            "PageSize/Media Size: *A4 Letter Legal A4.Borderless \
             Letter.Borderless Custom.WIDTHxHEIGHT\n",
        );
        let (papers, _) = announced_papers(&announced).expect("papers");
        let media: Vec<&str> = papers.iter().map(|paper| paper.media.as_ref()).collect();
        assert_eq!(
            media,
            [
                "A4",
                "A4.Borderless",
                "Letter",
                "Letter.Borderless",
                "Legal",
                "Custom.WIDTHxHEIGHT"
            ]
        );
        // Nome simples e dimensões do base; envio exato.
        assert_eq!(papers[1].name, "A4 Borderless");
        assert!((papers[1].width_points - 210.0 * MM).abs() < 0.01);
        assert_eq!(papers[3].name, "Letter Borderless");
        assert!((papers[3].height_points - 11.0 * IN).abs() < 0.01);
        assert!(is_borderless_paper(&papers[1]));

        // IPP com hífen e dimensões no nome.
        let ipp = paper_from_media("iso_a4-borderless_210x297mm");
        assert_eq!(ipp.name, "A4 Borderless");
        assert_eq!(ipp.media, "iso_a4-borderless_210x297mm");
        assert!((ipp.height_points - 297.0 * MM).abs() < 0.01);

        // Sem borda não tem margem na prévia nem no envio.
        let mut options = crate::printing::PrintOptions {
            paper: papers[1].clone(),
            margin_mm: 10.0,
            ..Default::default()
        };
        assert_eq!(options.normalized().margin_mm, 0.0);
        options.paper = papers[0].clone();
        assert_eq!(options.normalized().margin_mm, 10.0);

        // Personalizado sem borda mantém o marcador no envio.
        let custom = custom_paper("Custom.WIDTHxHEIGHT.Borderless", 100.0, 150.0);
        assert_eq!(custom.name, "Custom Borderless");
        assert_eq!(custom.media, "Custom.100x150mm.Borderless");
        assert_eq!(custom_paper_dimensions(&custom.media), Some((100.0, 150.0)));
    }

    #[test]
    fn inch_unit_is_localized_only_in_the_label() {
        // Catálogo e anunciado com medida em polegadas: o
        // rótulo passa pela tradução da unidade ("pol" em
        // português), o nome enviado à fila não muda.
        let known = paper_from_media("4x6");
        assert_eq!(known.name, "4 x 6 in");
        assert_eq!(paper_label(&known), "4 x 6 in");
        let announced = paper_from_media("13x19in");
        assert_eq!(announced.media, "13x19in");
        assert_eq!(paper_label(&announced), "13x19 in");
        let borderless = paper_from_media("8x10.Borderless");
        assert_eq!(paper_label(&borderless), "8 x 10 in borderless");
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
