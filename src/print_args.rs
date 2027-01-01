//! Argumentos do comando `lp` do CUPS e leitura da resposta dele.
//!
//! Regra desta frente: **opção escolhida é opção enviada**. Toda
//! opção vira argumento explícito, inclusive o valor "padrão" (um
//! lado só, não intercalar, colorido, tamanho real): não enviar
//! significa deixar o padrão da fila decidir em silêncio, e uma fila
//! com padrão frente e verso estraga a passada de ímpares do frente e
//! verso manual. As únicas ausências deliberadas estão documentadas
//! em `lp_arguments_with`.
//!
//! Funções puras, sem executar nada, para os testes capturarem o
//! argv exato de cada modo.

use crate::i18n::{tr, trf};
use crate::printing::{Duplex, PageSet, PrintColor, PrintOptions, PrintOrientation, PrintScale};
use std::path::Path;

/// Valor de `orientation-requested` (IPP) para a orientação da folha
/// e a rotação pedidas. `None` = orientação automática sem rotação:
/// deixar o CUPS orientar cada página é a própria semântica do
/// "automática" escolhido, não uma omissão.
///
/// Tabela de semântica (ângulo = base da orientação + rotação):
///
/// | Orientação | Rotação | Ângulo | `orientation-requested` |
/// |------------|---------|--------|-------------------------|
/// | Retrato    | 0°      | 0°     | 3 (retrato)             |
/// | Retrato    | 90°     | 90°    | 4 (paisagem)            |
/// | Retrato    | 180°    | 180°   | 6 (retrato invertido)   |
/// | Retrato    | 270°    | 270°   | 5 (paisagem invertida)  |
/// | Paisagem   | 0°      | 90°    | 4                       |
/// | Paisagem   | 90°     | 180°   | 6                       |
/// | Paisagem   | 180°    | 270°   | 5                       |
/// | Paisagem   | 270°    | 0°     | 3                       |
/// | Automática | 0°      | —      | (não envia: CUPS decide por página) |
/// | Automática | 90°     | 90°    | 4                       |
/// | Automática | 180°    | 180°   | 6                       |
/// | Automática | 270°    | 270°   | 5                       |
///
/// Atenção aos valores 5 e 6: no IPP, 5 é paisagem invertida (270°)
/// e 6 é retrato invertido (180°) — a tabela antiga trocava os dois,
/// e pedir 180° no caminho rápido imprimia 270°.
///
/// Rotação e orientação são conceitos diferentes que o caminho
/// rápido funde num número só: aqui, a rotação gira a folha junto.
/// Na renderização local (N-up/cinza/margem) e na pré-visualização, a
/// folha segue a orientação e o conteúdo gira dentro dela. O sentido
/// do giro (horário na prévia, convenção do IPP no filtro) só a
/// impressora real confirma.
pub fn orientation_requested_value(orientation: PrintOrientation, rotation: i32) -> Option<u32> {
    let rotation = rotation.rem_euclid(360);
    let base = match orientation {
        PrintOrientation::Portrait => Some(0),
        PrintOrientation::Landscape => Some(90),
        PrintOrientation::Auto => None,
    };
    let angle = match base {
        Some(base) => (base + rotation).rem_euclid(360),
        None => {
            if rotation == 0 {
                return None;
            }
            rotation
        }
    };
    Some(match angle {
        0 => 3,
        90 => 4,
        180 => 6,
        270 => 5,
        // Rotação fora dos múltiplos de 90° não tem equivalente IPP;
        // a interface só oferece 0/90/180/270. Retrato é o retorno
        // seguro em vez de inventar um valor.
        _ => 3,
    })
}

/// Argumentos do `lp` para enviar o PDF com as opções pedidas.
#[cfg(test)]
pub fn lp_arguments(options: &PrintOptions, path: &Path, job_title: &str) -> Vec<String> {
    lp_arguments_with(options, path, job_title, None, false)
}

/// Como `lp_arguments`, com lista explícita de páginas e ordem
/// reversa — a passada do frente e verso manual em seleção parcial.
///
/// O que vai sempre, explicitamente:
///
/// - `-n` cópias (inclusive 1);
/// - `-P` intervalo, ou a lista explícita de páginas quando dada;
/// - `page-set=all|even|odd` (omitido só com lista explícita, que já
///   é a seleção exata — somar `page-set` aí filtraria de novo);
/// - `Collate=True|False` (grafia documentada do CUPS);
/// - `sides=one-sided|two-sided-long-edge|two-sided-short-edge`,
///   inclusive um lado só;
/// - `print-color-mode=color|monochrome`, inclusive colorido;
/// - `media=<papel>`;
/// - escala: ajustar = `fit-to-page=true` + `print-scaling=fit`;
///   tamanho real e percentual 100 = `fit-to-page=false` +
///   `scaling=100` + `print-scaling=none`. Percentual diferente de
///   100 nunca chega aqui com o arquivo original: ele é composto
///   localmente já no percentual escolhido (o `scaling=N` do envio
///   direto é opção dos filtros de imagem e o filtro de PDF não o
///   aplica de forma confiável) e o envio do composto fixa escala
///   100 sem reescala — nenhum `scaling=N` órfão sai daqui;
/// - `outputorder=normal|reverse` (normal explícito, para o padrão
///   da fila não inverter a pilha em silêncio);
/// - `orientation-requested` conforme a tabela de
///   `orientation_requested_value` (ausente só no automática sem
///   rotação, cuja semântica é o CUPS orientar por página).
///
/// O que não vai, de propósito: `number-up` e margens — N-up e
/// margens são compostos localmente (a prévia é a folha composta) e o
/// envio recebe a folha pronta com 1 página por folha. Impressora
/// `None` não envia `-d`: é a padrão do CUPS, e a interface
/// pré-seleciona a padrão pelo nome sempre que a descobre.
///
/// Combinação `-P` + `page-set` (intervalo com pares/ímpares): o
/// intervalo recorta e o `page-set` filtra; a semântica exata do
/// filtro nessa combinação só a impressora real confirma. A passada
/// manual em seleção parcial não depende dela (lista explícita).
pub fn lp_arguments_with(
    options: &PrintOptions,
    path: &Path,
    job_title: &str,
    explicit_pages: Option<&[u32]>,
    reverse_output: bool,
) -> Vec<String> {
    let options = options.normalized();
    let mut args: Vec<String> = Vec::new();
    let option = |args: &mut Vec<String>, value: String| {
        args.push("-o".to_string());
        args.push(value);
    };
    if let Some(printer) = &options.printer {
        args.push("-d".to_string());
        args.push(printer.clone());
    }
    if !job_title.is_empty() {
        args.push("-t".to_string());
        args.push(job_title.to_string());
    }
    args.push("-n".to_string());
    args.push(options.copies.max(1).to_string());
    if let Some(pages) = explicit_pages.filter(|pages| !pages.is_empty()) {
        args.push("-P".to_string());
        args.push(
            pages
                .iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(","),
        );
    } else if let Some((start, end)) = options.page_range {
        let from = start.max(1);
        let to = end.max(from);
        args.push("-P".to_string());
        args.push(format!("{from}-{to}"));
    }
    option(&mut args, "document-format=application/pdf".to_string());
    if explicit_pages.is_none_or(|pages| pages.is_empty()) {
        option(
            &mut args,
            format!(
                "page-set={}",
                match options.page_set {
                    PageSet::All => "all",
                    PageSet::Even => "even",
                    PageSet::Odd => "odd",
                }
            ),
        );
    }
    option(
        &mut args,
        format!("Collate={}", if options.collate { "True" } else { "False" }),
    );
    option(
        &mut args,
        format!(
            "sides={}",
            match options.duplex {
                Duplex::OneSided => "one-sided",
                Duplex::LongEdge => "two-sided-long-edge",
                Duplex::ShortEdge => "two-sided-short-edge",
            }
        ),
    );
    option(
        &mut args,
        format!(
            "print-color-mode={}",
            match options.color {
                PrintColor::Color => "color",
                PrintColor::Grayscale => "monochrome",
            }
        ),
    );
    option(&mut args, format!("media={}", options.paper.media));
    if let Some(value) = orientation_requested_value(options.orientation, options.rotation) {
        option(&mut args, format!("orientation-requested={value}"));
    }
    match options.scale {
        // Ajustar à área de impressão no envio direto é o
        // ajuste da própria fila à área dela — a mesma área
        // que a prévia mostrou; compor aqui só quando outro
        // motivo pede, com a geometria já dentro da área.
        PrintScale::FitToPrintableArea | PrintScale::FitToPage => {
            option(&mut args, "fit-to-page=true".to_string());
            option(&mut args, "print-scaling=fit".to_string());
        }
        PrintScale::ActualSize => {
            option(&mut args, "fit-to-page=false".to_string());
            option(&mut args, "scaling=100".to_string());
            option(&mut args, "print-scaling=none".to_string());
        }
        PrintScale::Percent(_) => {
            // Percentual 100 é tamanho real. Percentual diferente
            // de 100 só chega aqui com o arquivo já composto na
            // escala escolhida (ver `raster_reasons`): fixar 100
            // sem reescala é o honesto; `scaling=N` seria ignorado
            // pelo filtro de PDF e a escala sairia errada em
            // silêncio.
            option(&mut args, "fit-to-page=false".to_string());
            option(&mut args, "scaling=100".to_string());
            option(&mut args, "print-scaling=none".to_string());
        }
    }
    option(
        &mut args,
        format!(
            "outputorder={}",
            if reverse_output { "reverse" } else { "normal" }
        ),
    );
    // Opções avançadas da impressora, escolhidas na seção
    // recolhida: nome=valor como a fila anunciou.
    for (name, value) in &options.printer_options {
        option(&mut args, format!("{name}={value}"));
    }
    args.push(path.to_string_lossy().into_owned());
    args
}

/// Identificador do trabalho na saída do `lp`
/// (`request id is Escritorio-123 (1 file(s))` → `Escritorio-123`).
///
/// O `lp` roda com `LC_ALL=C` justamente para esta leitura ser
/// confiável sem depender do idioma do sistema (o nome da impressora
/// não muda com o idioma). Saída fora do formato conhecido devolve
/// `None` — nunca um identificador inventado.
pub fn parse_lp_request_id(stdout: &str) -> Option<String> {
    for line in stdout.lines() {
        let line = line.trim();
        let Some(rest) = line.strip_prefix("request id is ") else {
            continue;
        };
        let id = rest.split_whitespace().next()?;
        if is_valid_cups_job_id(id) {
            return Some(id.to_string());
        }
    }
    None
}

/// Identificador de trabalho do CUPS: `nome-da-impressora-NNN`, sem
/// espaço e sem começar com `-` (nunca vira opção de outro comando).
pub fn is_valid_cups_job_id(id: &str) -> bool {
    !id.is_empty()
        && !id.starts_with('-')
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        && id
            .rsplit('-')
            .next()
            .is_some_and(|number| !number.is_empty() && number.chars().all(|c| c.is_ascii_digit()))
}

/// Argumentos do comando `cancel` para cancelar um trabalho no CUPS.
pub fn cancel_arguments(job_id: &str) -> Option<Vec<String>> {
    if is_valid_cups_job_id(job_id) {
        Some(vec![job_id.to_string()])
    } else {
        None
    }
}

/// Traduz a falha do `lp` para português claro para leigo.
///
/// Os casos conhecidos viram explicação e próximo passo; o resto
/// ganha moldura em português com o detalhe do sistema no fim,
/// curto e rotulado, só para ajudar a diagnosticar — nunca o inglês
/// cru como se fosse a mensagem.
pub fn translate_lp_error(stderr: &str, printer: Option<&str>) -> String {
    let detail = stderr
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    let lower = detail.to_lowercase();
    if lower.contains("does not exist")
        || lower.contains("unknown destination")
        || lower.contains("unknown printer")
        || (lower.contains("not found") && lower.contains("printer"))
    {
        return match printer {
            Some(printer) => trf("The printer \"{printer}\" does not exist or is no longer available. Open the print dialog, choose another printer and try again.", &[("printer", printer.to_string())]),
            None => tr("The default printer does not exist or is no longer available. Open the print dialog, choose another printer and try again."),
        };
    }
    if lower.contains("no default destination") || lower.contains("no default printer") {
        return tr("There is no default printer set in the system. Open the print dialog and choose a printer by name.");
    }
    if lower.contains("connection refused")
        || lower.contains("unable to connect")
        || lower.contains("server-error")
        || lower.contains("service unavailable")
    {
        return tr("The printer did not answer. Check that it is on and connected, then try again; you can still save as PDF.");
    }
    if lower.contains("not accepting jobs") {
        return match printer {
            Some(printer) => trf("The printer \"{printer}\" is not printing right now (it may be paused). Check the printer and try again.", &[("printer", printer.to_string())]),
            None => tr("The default printer is not printing right now (it may be paused). Check the printer and try again."),
        };
    }
    if lower.contains("disabled") || lower.contains("paused") {
        return match printer {
            Some(printer) => trf("The printer \"{printer}\" is paused or disabled. Re-enable the printer and try again.", &[("printer", printer.to_string())]),
            None => tr("The default printer is paused or disabled. Re-enable the printer and try again."),
        };
    }
    let _ = detail;
    tr("Could not send to the printer. Check that it is on, has paper and shows no error, and try again.")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::printing::PAPER_A4;

    fn joined(options: &PrintOptions) -> String {
        lp_arguments(options, Path::new("/tmp/doc.pdf"), "doc.pdf").join(" ")
    }

    #[test]
    fn rotation_table_whole() {
        use PrintOrientation::{Auto, Landscape, Portrait};
        // Retrato: 0/90/180/270 → 3/4/6/5 (5 e 6 não são trocados).
        assert_eq!(orientation_requested_value(Portrait, 0), Some(3));
        assert_eq!(orientation_requested_value(Portrait, 90), Some(4));
        assert_eq!(orientation_requested_value(Portrait, 180), Some(6));
        assert_eq!(orientation_requested_value(Portrait, 270), Some(5));
        // Paisagem soma 90°.
        assert_eq!(orientation_requested_value(Landscape, 0), Some(4));
        assert_eq!(orientation_requested_value(Landscape, 90), Some(6));
        assert_eq!(orientation_requested_value(Landscape, 180), Some(5));
        assert_eq!(orientation_requested_value(Landscape, 270), Some(3));
        // Automática: sem rotação, o CUPS orienta por página.
        assert_eq!(orientation_requested_value(Auto, 0), None);
        assert_eq!(orientation_requested_value(Auto, 90), Some(4));
        assert_eq!(orientation_requested_value(Auto, 180), Some(6));
        assert_eq!(orientation_requested_value(Auto, 270), Some(5));
        // Rotação negativa normaliza.
        assert_eq!(orientation_requested_value(Portrait, -90), Some(5));
    }

    #[test]
    fn one_sided_is_sent_explicitly() {
        // O defeito que estragava a passada de ímpares: "um lado"
        // não enviava nada e a fila duplex decidia.
        let args = joined(&PrintOptions::default());
        assert!(args.contains("sides=one-sided"), "{args}");
        assert!(args.contains("page-set=all"), "{args}");
        assert!(args.contains("print-color-mode=color"), "{args}");
        assert!(args.contains("media=A4"), "{args}");
        assert!(args.contains("-n 1"), "{args}");
        assert!(args.contains("outputorder=normal"), "{args}");
    }

    #[test]
    fn advanced_printer_options_are_sent_as_announced() {
        let options = PrintOptions {
            printer_options: vec![
                ("BRInputSlot".to_string(), "Tray2".to_string()),
                ("BRMediaType".to_string(), "Glossy".to_string()),
                // Duplicado do diálogo nunca sai duas vezes.
                ("Duplex".to_string(), "None".to_string()),
            ],
            ..PrintOptions::default()
        };
        let args = joined(&options);
        assert!(args.contains("-o BRInputSlot=Tray2"), "{args}");
        assert!(args.contains("-o BRMediaType=Glossy"), "{args}");
        assert!(!args.contains("Duplex=None"), "{args}");
    }

    #[test]
    fn duplex_long_and_short_edge_are_sent() {
        let long = PrintOptions {
            duplex: Duplex::LongEdge,
            ..PrintOptions::default()
        };
        assert!(joined(&long).contains("sides=two-sided-long-edge"));
        let short = PrintOptions {
            duplex: Duplex::ShortEdge,
            ..PrintOptions::default()
        };
        assert!(joined(&short).contains("sides=two-sided-short-edge"));
    }

    #[test]
    fn odd_even_and_reverse_output_are_sent() {
        let odd = PrintOptions {
            page_set: PageSet::Odd,
            ..PrintOptions::default()
        };
        assert!(joined(&odd).contains("page-set=odd"));
        let even_reverse = lp_arguments_with(
            &PrintOptions {
                page_set: PageSet::Even,
                ..PrintOptions::default()
            },
            Path::new("/tmp/doc.pdf"),
            "doc.pdf",
            None,
            true,
        )
        .join(" ");
        assert!(even_reverse.contains("page-set=even"), "{even_reverse}");
        assert!(
            even_reverse.contains("outputorder=reverse"),
            "{even_reverse}"
        );
        assert!(even_reverse.contains("sides=one-sided"), "{even_reverse}");
    }

    #[test]
    fn explicit_page_list_replaces_range_and_page_set() {
        let args = lp_arguments_with(
            &PrintOptions {
                page_range: Some((2, 9)),
                page_set: PageSet::Even,
                ..PrintOptions::default()
            },
            Path::new("/tmp/doc.pdf"),
            "doc.pdf",
            Some(&[3, 5, 7]),
            true,
        )
        .join(" ");
        assert!(args.contains("-P 3,5,7"), "{args}");
        assert!(!args.contains("page-set="), "{args}");
        assert!(args.contains("outputorder=reverse"), "{args}");
    }

    #[test]
    fn scale_is_always_explicit() {
        let fit = PrintOptions {
            scale: PrintScale::FitToPage,
            ..PrintOptions::default()
        };
        let args = joined(&fit);
        assert!(args.contains("fit-to-page=true"), "{args}");
        assert!(args.contains("print-scaling=fit"), "{args}");
        assert!(!args.contains(" scaling="), "{args}");

        // Ajustar à área de impressão: a fila ajusta à área
        // dela no envio direto, a mesma da prévia.
        let fit_printable = PrintOptions {
            scale: PrintScale::FitToPrintableArea,
            printable_area: Some(crate::printable_area::PrintableArea {
                left_points: 10.0,
                top_points: 10.0,
                right_points: 10.0,
                bottom_points: 10.0,
            }),
            ..PrintOptions::default()
        };
        let args = joined(&fit_printable);
        assert!(args.contains("fit-to-page=true"), "{args}");
        assert!(args.contains("print-scaling=fit"), "{args}");

        let actual = joined(&PrintOptions::default());
        assert!(actual.contains("fit-to-page=false"), "{actual}");
        assert!(actual.contains("scaling=100"), "{actual}");
        assert!(actual.contains("print-scaling=none"), "{actual}");

        // Percentual 100 = tamanho real, com print-scaling junto.
        // Percentual diferente de 100 é composto localmente já na
        // escala escolhida; o argv do composto fixa 100 sem
        // reescala — nunca um `scaling=80` órfão que o filtro de
        // PDF ignoraria em silêncio.
        for percent in [100, 80] {
            let options = PrintOptions {
                scale: PrintScale::Percent(percent),
                ..PrintOptions::default()
            };
            let args = joined(&options);
            assert!(args.contains("fit-to-page=false"), "{args}");
            assert!(args.contains("scaling=100"), "{args}");
            assert!(args.contains("print-scaling=none"), "{args}");
            assert!(!args.contains("scaling=80"), "{args}");
        }
    }

    #[test]
    fn copies_collate_paper_range_and_color_are_explicit() {
        let options = PrintOptions {
            printer: Some("Escritorio".to_string()),
            page_range: Some((2, 5)),
            copies: 3,
            collate: false,
            paper: PAPER_A4.clone(),
            color: PrintColor::Grayscale,
            ..PrintOptions::default()
        };
        let args = joined(&options);
        assert!(args.contains("-d Escritorio"), "{args}");
        assert!(args.contains("-P 2-5"), "{args}");
        assert!(args.contains("-n 3"), "{args}");
        assert!(args.contains("Collate=False"), "{args}");
        assert!(args.contains("print-color-mode=monochrome"), "{args}");

        let collated = PrintOptions {
            collate: true,
            ..PrintOptions::default()
        };
        assert!(joined(&collated).contains("Collate=True"));
    }

    #[test]
    fn rotation_and_orientation_reach_the_argv() {
        for (orientation, rotation, expected) in [
            (PrintOrientation::Portrait, 180, "orientation-requested=6"),
            (PrintOrientation::Portrait, 270, "orientation-requested=5"),
            (PrintOrientation::Landscape, 0, "orientation-requested=4"),
            (PrintOrientation::Auto, 90, "orientation-requested=4"),
        ] {
            let options = PrintOptions {
                orientation,
                rotation,
                ..PrintOptions::default()
            };
            assert!(joined(&options).contains(expected), "{}", joined(&options));
        }
        // Automática sem rotação: sem orientation-requested, de
        // propósito (o CUPS orienta por página).
        let auto = PrintOptions {
            orientation: PrintOrientation::Auto,
            ..PrintOptions::default()
        };
        assert!(!joined(&auto).contains("orientation-requested"));
    }

    #[test]
    fn n_up_is_composed_locally_not_sent_as_number_up() {
        // N-up é composto aqui (prévia fiel); o argv do envio recebe
        // a folha pronta, sem number-up para o filtro compor de novo.
        let options = PrintOptions {
            pages_per_sheet: 2,
            ..PrintOptions::default()
        };
        let args = joined(&options);
        assert!(!args.contains("number-up"), "{args}");
        assert!(args.contains("sides=one-sided"), "{args}");
    }

    #[test]
    fn request_id_is_parsed_and_validated() {
        assert_eq!(
            parse_lp_request_id("request id is Escritorio-123 (1 file(s))\n"),
            Some("Escritorio-123".to_string())
        );
        assert_eq!(parse_lp_request_id(""), None);
        assert_eq!(parse_lp_request_id("request id is "), None);
        assert_eq!(parse_lp_request_id("random junk"), None);
        assert!(is_valid_cups_job_id("HP-Sala_2-45"));
        assert!(!is_valid_cups_job_id("-45"));
        assert!(!is_valid_cups_job_id("with space-1"));
        assert!(!is_valid_cups_job_id("NoNumber"));
        assert_eq!(
            cancel_arguments("Escritorio-123"),
            Some(vec!["Escritorio-123".to_string()])
        );
        assert_eq!(cancel_arguments("--help"), None);
    }

    #[test]
    fn lp_errors_are_translated_for_the_user() {
        let error = translate_lp_error(
            "lp: Error - The printer or class does not exist.",
            Some("Escritorio"),
        );
        assert!(error.contains("does not exist"), "{error}");
        assert!(error.contains("Escritorio"), "{error}");
        assert!(!error.contains("lp: Error"), "{error}");

        let error = translate_lp_error("lp: No default destination.", None);
        assert!(error.contains("default printer"), "{error}");

        let error = translate_lp_error("lp: Connection refused", Some("HP"));
        assert!(error.contains("did not answer"), "{error}");

        let error = translate_lp_error("lp: something strange happened", Some("HP"));
        assert!(error.contains("Could not send to the printer"), "{error}");
        assert!(!error.contains("lp:"), "{error}");
    }
}
