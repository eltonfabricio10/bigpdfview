//! Reserva da sonda da impressora: quando o anúncio comum
//! (`lpoptions`) não traz opções, endereço ou driver — fila
//! temporária de rede, que o sistema cria na hora e às vezes
//! não consegue criar —, pergunta direto ao serviço de
//! impressão o que a fila suporta (atributos IPP) e monta a
//! mesma lista da aba de opções. Só completa o que falta:
//! opção anunciada pelo caminho comum nunca é trocada, e
//! campo que ninguém anuncia continua fora, sem inventar.

use crate::print_history::{percent_encode, push_ipp_attribute, query_cups_ipp};
use crate::printer_options::{
    controlled_in_dialog, readable_address, readable_connection, readable_driver, PrinterOption,
    PrinterSystemInfo,
};
use crate::printing::Duplex;
use std::collections::HashMap;

/// O que a reserva descobriu: cartão da máquina, opções
/// suportadas e frente e verso, no mesmo formato do anúncio
/// comum.
pub struct PrinterFallback {
    pub info: PrinterSystemInfo,
    pub options: Vec<PrinterOption>,
    pub duplex: Option<Vec<Duplex>>,
}

/// Pergunta ao serviço local. Bloqueia até o tempo limite da
/// consulta — chamar fora da interface, como a sonda comum.
pub fn query_printer_fallback(printer: &str) -> Option<PrinterFallback> {
    let payload = query_cups_ipp(printer, &build_request(printer))?;
    parse_printer_fallback(&payload, printer)
}

fn build_request(printer: &str) -> Vec<u8> {
    // Get-Printer-Attributes (0x000B), só o que a aba mostra:
    // cartão da máquina e o suportado de cada opção.
    let mut request = vec![1, 1, 0, 11, 0, 0, 0, 1, 1];
    push_ipp_attribute(&mut request, 0x47, "attributes-charset", b"utf-8");
    push_ipp_attribute(&mut request, 0x48, "attributes-natural-language", b"en");
    let uri = format!("ipp://localhost/printers/{}", percent_encode(printer));
    push_ipp_attribute(&mut request, 0x45, "printer-uri", uri.as_bytes());
    if let Ok(user) = std::env::var("USER") {
        if !user.is_empty() {
            push_ipp_attribute(&mut request, 0x42, "requesting-user-name", user.as_bytes());
        }
    }
    let wanted = [
        "printer-make-and-model",
        "printer-info",
        "printer-location",
        "printer-state",
        "device-uri",
        "ppd-name",
        "media-supported",
        "media-default",
        "media-source-supported",
        "media-source-default",
        "media-type-supported",
        "media-type-default",
        "sides-supported",
        "sides-default",
        "print-color-mode-supported",
        "print-color-mode-default",
        "print-quality-supported",
        "print-quality-default",
        "output-bin-supported",
        "output-bin-default",
        "orientation-requested-supported",
        "orientation-requested-default",
        "printer-resolution-supported",
        "printer-resolution-default",
    ];
    for (index, name) in wanted.iter().enumerate() {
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
    request.push(3);
    request
}

#[derive(Clone, Debug, PartialEq)]
enum AttrValue {
    Text(String),
    Integer(i32),
    Resolution(i32, i32),
}

impl AttrValue {
    fn text(&self) -> Option<&str> {
        match self {
            AttrValue::Text(text) if !text.trim().is_empty() => Some(text.trim()),
            _ => None,
        }
    }

    fn integer(&self) -> Option<i32> {
        match self {
            AttrValue::Integer(value) => Some(*value),
            _ => None,
        }
    }
}

type Attributes = HashMap<String, Vec<AttrValue>>;

fn first_text<'a>(attributes: &'a Attributes, name: &str) -> Option<&'a str> {
    attributes
        .get(name)
        .and_then(|values| values.first())
        .and_then(AttrValue::text)
}

/// Lê a resposta: atributos simples do grupo da impressora.
/// Coleção (área imprimível e afins) é pulada inteira, sem
/// membro vazando como atributo da fila.
fn parse_attributes(payload: &[u8]) -> Option<Attributes> {
    if payload.len() < 8 {
        return None;
    }
    let status = u16::from_be_bytes([payload[2], payload[3]]);
    if status >= 0x0100 {
        return None;
    }
    let mut attributes: Attributes = HashMap::new();
    let mut last_name = String::new();
    let mut collection_depth = 0usize;
    let mut index = 8usize;
    while index < payload.len() {
        let tag = payload[index];
        index += 1;
        if tag == 3 {
            break;
        }
        if tag < 0x10 {
            last_name.clear();
            continue;
        }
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
        let raw = &payload[index..index + value_len];
        index += value_len;
        match tag {
            // Começo/fim de coleção: dentro dela, nada é
            // atributo simples da fila.
            0x34 => {
                collection_depth += 1;
                continue;
            }
            0x37 => {
                collection_depth = collection_depth.saturating_sub(1);
                continue;
            }
            _ if collection_depth > 0 => continue,
            _ => {}
        }
        let value = match tag {
            0x21 | 0x23 if raw.len() == 4 => {
                AttrValue::Integer(i32::from_be_bytes(raw.try_into().ok()?))
            }
            0x32 if raw.len() == 9 => AttrValue::Resolution(
                i32::from_be_bytes(raw[0..4].try_into().ok()?),
                i32::from_be_bytes(raw[4..8].try_into().ok()?),
            ),
            0x41..=0x49 => AttrValue::Text(String::from_utf8_lossy(raw).into_owned()),
            _ => continue,
        };
        if name.is_empty() {
            if !last_name.is_empty() {
                attributes.entry(last_name.clone()).or_default().push(value);
            }
        } else {
            last_name = name.clone();
            attributes.entry(name).or_default().push(value);
        }
    }
    Some(attributes)
}

/// Uma opção suportada no formato da lista anunciada: nome
/// que o envio entende, valores como anunciados e o padrão
/// da fila. Espelhada do diálogo nasce marcada, como no
/// caminho comum.
fn supported_option(
    attributes: &Attributes,
    supported: &str,
    default: &str,
    name: &str,
    description: &str,
    map: fn(&AttrValue) -> Option<String>,
) -> Option<PrinterOption> {
    let mut values: Vec<String> = Vec::new();
    for value in attributes.get(supported)? {
        if let Some(value) = map(value) {
            if !values.contains(&value) {
                values.push(value);
            }
        }
    }
    if values.is_empty() {
        return None;
    }
    let default = attributes
        .get(default)
        .and_then(|values| values.first())
        .and_then(map)
        .filter(|value| values.contains(value))
        .unwrap_or_else(|| values[0].clone());
    Some(PrinterOption {
        name: name.to_string(),
        description: description.to_string(),
        values,
        default,
        controlled_in_dialog: controlled_in_dialog(name),
    })
}

fn as_text(value: &AttrValue) -> Option<String> {
    value.text().map(str::to_string)
}

fn quality_name(value: &AttrValue) -> Option<String> {
    // Qualidade anunciada em número; o envio entende o nome.
    match value.integer()? {
        3 => Some("draft".to_string()),
        4 => Some("normal".to_string()),
        5 => Some("high".to_string()),
        _ => None,
    }
}

fn orientation_name(value: &AttrValue) -> Option<String> {
    match value.integer()? {
        3 => Some("portrait".to_string()),
        4 => Some("landscape".to_string()),
        5 => Some("reverse-landscape".to_string()),
        6 => Some("reverse-portrait".to_string()),
        _ => None,
    }
}

fn resolution_name(value: &AttrValue) -> Option<String> {
    match value {
        AttrValue::Resolution(x, y) if *x > 0 && *y > 0 => {
            if x == y {
                Some(format!("{x}dpi"))
            } else {
                Some(format!("{x}x{y}dpi"))
            }
        }
        _ => as_text(value),
    }
}

/// Monta cartão, opções e frente e verso da resposta.
/// `None` = resposta ilegível ou de erro.
pub fn parse_printer_fallback(payload: &[u8], printer: &str) -> Option<PrinterFallback> {
    let attributes = parse_attributes(payload)?;
    let device_uri = first_text(&attributes, "device-uri");
    let mut info = PrinterSystemInfo {
        model: first_text(&attributes, "printer-make-and-model")
            .or_else(|| first_text(&attributes, "printer-info"))
            .map(str::to_string),
        state: attributes
            .get("printer-state")
            .and_then(|values| values.first())
            .and_then(AttrValue::integer)
            .and_then(|state| match state {
                3 => Some(crate::i18n::tr("Ready")),
                4 => Some(crate::i18n::tr("Printing")),
                5 => Some(crate::i18n::tr("Paused")),
                _ => None,
            }),
        location: first_text(&attributes, "printer-location").map(str::to_string),
        connection: device_uri.and_then(readable_connection),
        address: device_uri.and_then(readable_address),
        driver: first_text(&attributes, "ppd-name").and_then(|name| readable_driver(name, printer)),
    };
    // Fila temporária de rede (`implicitclass://`): o endereço
    // dela é o nome da própria fila, mas ela é sem driver por
    // definição — isso o cartão pode dizer sem inventar.
    if info.driver.is_none() && device_uri.is_some_and(|uri| uri.starts_with("implicitclass://")) {
        info.driver = Some(crate::i18n::tr("Built-in (no driver needed)"));
    }
    let options = [
        supported_option(
            &attributes,
            "media-supported",
            "media-default",
            "media",
            "Media Size",
            as_text,
        ),
        supported_option(
            &attributes,
            "media-source-supported",
            "media-source-default",
            "media-source",
            "Media Source",
            as_text,
        ),
        supported_option(
            &attributes,
            "media-type-supported",
            "media-type-default",
            "media-type",
            "Media Type",
            as_text,
        ),
        supported_option(
            &attributes,
            "print-color-mode-supported",
            "print-color-mode-default",
            "print-color-mode",
            "Print Color Mode",
            as_text,
        ),
        supported_option(
            &attributes,
            "print-quality-supported",
            "print-quality-default",
            "print-quality",
            "Print Quality",
            quality_name,
        ),
        supported_option(
            &attributes,
            "sides-supported",
            "sides-default",
            "sides",
            "Two-Sided Printing",
            as_text,
        ),
        supported_option(
            &attributes,
            "output-bin-supported",
            "output-bin-default",
            "output-bin",
            "Output Tray",
            as_text,
        ),
        supported_option(
            &attributes,
            "orientation-requested-supported",
            "orientation-requested-default",
            "orientation-requested",
            "Orientation",
            orientation_name,
        ),
        supported_option(
            &attributes,
            "printer-resolution-supported",
            "printer-resolution-default",
            "printer-resolution",
            "Resolution",
            resolution_name,
        ),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();
    let duplex = attributes.get("sides-supported").map(|values| {
        let mut duplex = vec![Duplex::OneSided];
        for value in values.iter().filter_map(AttrValue::text) {
            let mode = match value {
                "two-sided-long-edge" => Some(Duplex::LongEdge),
                "two-sided-short-edge" => Some(Duplex::ShortEdge),
                _ => None,
            };
            if let Some(mode) = mode {
                if !duplex.contains(&mode) {
                    duplex.push(mode);
                }
            }
        }
        duplex
    });
    Some(PrinterFallback {
        info,
        options,
        duplex,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attr(out: &mut Vec<u8>, tag: u8, name: &str, value: &[u8]) {
        out.push(tag);
        out.extend_from_slice(&(name.len() as u16).to_be_bytes());
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(&(value.len() as u16).to_be_bytes());
        out.extend_from_slice(value);
    }

    fn texts(out: &mut Vec<u8>, name: &str, values: &[&str]) {
        for (index, value) in values.iter().enumerate() {
            attr(
                out,
                0x44,
                if index == 0 { name } else { "" },
                value.as_bytes(),
            );
        }
    }

    fn integers(out: &mut Vec<u8>, name: &str, values: &[i32]) {
        for (index, value) in values.iter().enumerate() {
            attr(
                out,
                0x21,
                if index == 0 { name } else { "" },
                &value.to_be_bytes(),
            );
        }
    }

    /// Resposta fiel da Epson temporária: modelo com espaços,
    /// endereço de rede, tudo que ela suporta — e uma coleção
    /// no meio, que não pode vazar como opção.
    fn epson_payload() -> Vec<u8> {
        let mut out = vec![1, 1, 0, 0, 0, 0, 0, 1, 4];
        attr(
            &mut out,
            0x41,
            "printer-make-and-model",
            b"EPSON L3250 Series",
        );
        attr(
            &mut out,
            0x45,
            "device-uri",
            b"dnssd://EPSON%20L3250%20Series._ipp._tcp.local/?uuid=epson",
        );
        integers(&mut out, "printer-state", &[3]);
        texts(
            &mut out,
            "media-supported",
            &["iso_a4_210x297mm", "na_letter_8.5x11in"],
        );
        texts(&mut out, "media-default", &["iso_a4_210x297mm"]);
        texts(&mut out, "media-source-supported", &["main", "manual"]);
        texts(&mut out, "media-source-default", &["main"]);
        texts(
            &mut out,
            "media-type-supported",
            &["stationery", "photographic-glossy", "envelope"],
        );
        texts(&mut out, "media-type-default", &["stationery"]);
        texts(
            &mut out,
            "sides-supported",
            &["one-sided", "two-sided-long-edge", "two-sided-short-edge"],
        );
        texts(&mut out, "sides-default", &["one-sided"]);
        texts(
            &mut out,
            "print-color-mode-supported",
            &["color", "monochrome"],
        );
        integers(&mut out, "print-quality-supported", &[3, 4, 5]);
        integers(&mut out, "print-quality-default", &[4]);
        texts(&mut out, "output-bin-supported", &["face-down", "face-up"]);
        integers(&mut out, "orientation-requested-supported", &[3, 4, 5, 6]);
        // Coleção da área imprimível: membro não vira opção.
        attr(&mut out, 0x34, "media-col-database", b"");
        attr(&mut out, 0x4A, "", b"media-type");
        attr(&mut out, 0x44, "", b"stationery");
        attr(&mut out, 0x37, "", b"");
        out.push(3);
        out
    }

    #[test]
    fn epson_fallback_shows_address_and_every_supported_option() {
        let fallback =
            parse_printer_fallback(&epson_payload(), "EPSON_L3250_Series").expect("reserva");
        assert_eq!(fallback.info.model.as_deref(), Some("EPSON L3250 Series"));
        assert_eq!(fallback.info.state.as_deref(), Some("Ready"));
        assert_eq!(
            fallback.info.address.as_deref(),
            Some("EPSON L3250 Series._ipp._tcp.local")
        );
        let names: Vec<&str> = fallback
            .options
            .iter()
            .map(|option| option.name.as_str())
            .collect();
        assert_eq!(
            names,
            [
                "media",
                "media-source",
                "media-type",
                "print-color-mode",
                "print-quality",
                "sides",
                "output-bin",
                "orientation-requested"
            ]
        );
        let by_name = |name: &str| {
            fallback
                .options
                .iter()
                .find(|option| option.name == name)
                .expect("opção")
        };
        // Espelhada do diálogo marcada; escolha da pessoa, não.
        assert!(by_name("media").controlled_in_dialog);
        assert!(by_name("sides").controlled_in_dialog);
        assert!(by_name("print-color-mode").controlled_in_dialog);
        assert!(!by_name("media-source").controlled_in_dialog);
        assert!(!by_name("media-type").controlled_in_dialog);
        assert!(!by_name("print-quality").controlled_in_dialog);
        assert_eq!(by_name("print-quality").values, ["draft", "normal", "high"]);
        assert_eq!(by_name("print-quality").default, "normal");
        assert_eq!(
            by_name("orientation-requested").values,
            [
                "portrait",
                "landscape",
                "reverse-landscape",
                "reverse-portrait"
            ]
        );
        assert_eq!(
            fallback.duplex,
            Some(vec![Duplex::OneSided, Duplex::LongEdge, Duplex::ShortEdge])
        );
    }

    #[test]
    fn implicit_class_queue_is_driverless_without_invented_address() {
        let mut out = vec![1, 1, 0, 0, 0, 0, 0, 1, 4];
        attr(
            &mut out,
            0x45,
            "device-uri",
            b"implicitclass://EPSON_L3250_Series/",
        );
        out.push(3);
        let fallback = parse_printer_fallback(&out, "EPSON_L3250_Series").expect("reserva");
        assert_eq!(fallback.info.address, None);
        assert_eq!(
            fallback.info.driver.as_deref(),
            Some("Built-in (no driver needed)")
        );
        // Resposta de erro não vira anúncio.
        let mut error = vec![1, 1, 0x04, 0x06, 0, 0, 0, 1, 3];
        error.push(3);
        assert!(parse_printer_fallback(&error, "EPSON_L3250_Series").is_none());
    }
}
