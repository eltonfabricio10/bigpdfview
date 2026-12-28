//! Opções avançadas que a impressora anuncia (`lpoptions -l`):
//! origem do papel, tipo de papel, qualidade e o que mais a fila
//! oferecer. O que o diálogo já tem (papel, cor, frente e verso,
//! orientação, escala, cópias) não duplica aqui. Conhecido ganha
//! nome simples traduzido; o resto aparece como a impressora
//! anunciou, sem inventar tradução.

use crate::i18n::{tr, trf};

/// Uma opção anunciada: nome que o CUPS entende, descrição como
/// veio, valores possíveis e o padrão da fila (marcado com `*`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrinterOption {
    pub name: String,
    pub description: String,
    pub values: Vec<String>,
    pub default: String,
}

/// Nome/valor que cabe num `-o nome=valor` e no arquivo de
/// memória sem ambiguidade: letras, números e `-_.` só.
pub fn is_safe_option_part(part: &str) -> bool {
    !part.is_empty()
        && part.len() <= 64
        && part
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// Nome normalizado para comparar: minúsculas, sem separador
/// (`BRInputSlot`, `media-source` e `MediaSource` casam).
fn normalized_name(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect()
}

/// Opção que o diálogo já cobre em controle próprio (ou que é
/// geometria interna da fila): não entra na seção avançada.
fn already_in_dialog(name: &str) -> bool {
    let name = normalized_name(name);
    name.contains("duplex")
        || matches!(
            name.as_str(),
            "sides"
                | "pagesize"
                | "media"
                | "pageregion"
                | "imageablearea"
                | "paperdimension"
                | "hwmargins"
                | "colormodel"
                | "printcolormode"
                | "colormode"
                | "orientation"
                | "orientationrequested"
                | "copies"
                | "collate"
                | "numberup"
                | "pageranges"
                | "pageset"
                | "scaling"
                | "printscaling"
                | "fittopage"
                | "outputorder"
                | "booklet"
                | "mirror"
                | "documentformat"
        )
}

/// Lê a saída do `lpoptions -p <fila> -l`:
/// `Nome/Descrição: valor *padrão valor`. Opção com menos de
/// dois valores não é escolha e fica fora; nome/valor fora do
/// formato seguro também (nunca vira argumento estranho).
pub fn parse_printer_options(output: &str) -> Vec<PrinterOption> {
    let mut options = Vec::new();
    for line in output.lines() {
        let Some((name, rest)) = line.split_once('/') else {
            continue;
        };
        let Some((description, values)) = rest.split_once(':') else {
            continue;
        };
        let name = name.trim();
        if !is_safe_option_part(name) || already_in_dialog(name) {
            continue;
        }
        let mut parsed: Vec<String> = Vec::new();
        let mut default = String::new();
        for raw in values.split_whitespace() {
            let (is_default, value) = match raw.strip_prefix('*') {
                Some(value) => (true, value),
                None => (false, raw),
            };
            if !is_safe_option_part(value) || parsed.iter().any(|seen| seen == value) {
                continue;
            }
            if is_default {
                default = value.to_string();
            }
            parsed.push(value.to_string());
        }
        if parsed.len() < 2 {
            continue;
        }
        if default.is_empty() {
            default = parsed[0].clone();
        }
        if options
            .iter()
            .any(|option: &PrinterOption| option.name == name)
        {
            continue;
        }
        options.push(PrinterOption {
            name: name.to_string(),
            description: description.trim().to_string(),
            values: parsed,
            default,
        });
        if options.len() >= 64 {
            break;
        }
    }
    options
}

/// Rótulo simples da opção: conhecido traduzido, resto como veio.
pub fn option_label(option: &PrinterOption) -> String {
    let name = normalized_name(&option.name);
    if name.contains("inputslot") || name.contains("papersource") || name == "mediasource" {
        tr("Paper source")
    } else if name.contains("mediatype") || name.contains("papertype") {
        tr("Paper type")
    } else if name.contains("printquality") || name == "quality" {
        tr("Print quality")
    } else if name.contains("resolution") {
        tr("Resolution")
    } else if name.contains("outputbin") || name.contains("outputtray") {
        tr("Output tray")
    } else if name.contains("staple") {
        tr("Stapling")
    } else if option.description.is_empty() {
        option.name.clone()
    } else {
        option.description.clone()
    }
}

/// Rótulo simples do valor: conhecido traduzido, resto como veio
/// (resolução, código do fabricante e afins não se traduzem).
pub fn value_label(value: &str) -> String {
    // Bandeja numerada: Tray1, Cassette2, Drawer3…
    for prefix in ["Tray", "Cassette", "Drawer"] {
        if let Some(number) = value.strip_prefix(prefix) {
            if !number.is_empty() && number.chars().all(|c| c.is_ascii_digit()) {
                return trf("Tray {number}", &[("number", number.to_string())]);
            }
        }
    }
    match value {
        "Auto" | "AutoSelect" | "Automatic" => tr("Automatic"),
        "Manual" | "ManualFeed" | "MP" | "MPTray" => tr("Manual feed"),
        "Plain" | "PlainPaper" | "NormalPaper" => tr("Plain paper"),
        "Glossy" | "GlossyPaper" => tr("Glossy paper"),
        "Matte" | "MattePaper" => tr("Matte paper"),
        "Photo" | "PhotoPaper" => tr("Photo paper"),
        "Recycled" => tr("Recycled paper"),
        "Envelope" | "Envelopes" => tr("Envelope"),
        "Labels" | "Label" => tr("Labels"),
        "Cardstock" | "Thick" | "ThickPaper" => tr("Thick paper"),
        "Thin" | "ThinPaper" => tr("Thin paper"),
        "Transparency" => tr("Transparency"),
        "Draft" => tr("Draft"),
        "Normal" => tr("Normal"),
        "High" => tr("High"),
        "Best" => tr("Best"),
        "Fast" => tr("Fast"),
        "Fine" => tr("Fine"),
        "Color" | "Colour" => tr("In color"),
        "Grayscale" | "Greyscale" | "Gray" | "Grey" | "Monochrome" | "BlackWhite" => {
            tr("Grayscale")
        }
        "None" => tr("None"),
        "True" | "On" | "Yes" => tr("On"),
        "False" | "Off" | "No" => tr("Off"),
        other => other.to_string(),
    }
}

/// Escolhas que de fato viajam: seguras, sem repetir nome e sem
/// duplicar o que o diálogo já manda por controle próprio.
pub fn clean_choices(choices: &[(String, String)]) -> Vec<(String, String)> {
    let mut cleaned: Vec<(String, String)> = Vec::new();
    for (name, value) in choices {
        if !is_safe_option_part(name)
            || !is_safe_option_part(value)
            || already_in_dialog(name)
            || cleaned.iter().any(|(seen, _)| seen == name)
        {
            continue;
        }
        cleaned.push((name.clone(), value.clone()));
        if cleaned.len() >= 32 {
            break;
        }
    }
    cleaned
}

/// O que o sistema sabe da impressora além das opções: modelo,
/// estado, localização, endereço e driver, em linguagem simples.
/// Campo que o sistema não anuncia fica fora.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PrinterSystemInfo {
    pub model: Option<String>,
    pub state: Option<String>,
    pub location: Option<String>,
    pub address: Option<String>,
    pub driver: Option<String>,
}

impl PrinterSystemInfo {
    /// Linhas prontas para a aba: rótulo simples + valor.
    pub fn rows(&self) -> Vec<(String, String)> {
        [
            (tr("Model"), &self.model),
            (tr("State"), &self.state),
            (tr("Location"), &self.location),
            (tr("Address"), &self.address),
            (tr("Driver"), &self.driver),
        ]
        .into_iter()
        .filter_map(|(label, value)| value.clone().map(|value| (label, value)))
        .collect()
    }
}

/// Endereço legível a partir do URI do sistema: rede vira o
/// endereço da máquina, USB vira fabricante/modelo, sem esquema,
/// porta de bastidor nem número de série.
fn readable_address(uri: &str) -> Option<String> {
    let (scheme, rest) = uri.split_once("://")?;
    let rest = rest.split(['?', '#']).next().unwrap_or(rest);
    let decoded = rest.replace("%20", " ");
    let address = match scheme {
        "usb" => decoded.trim_matches('/').replace('/', " "),
        "ipp" | "ipps" | "http" | "https" | "socket" | "lpd" | "dnssd" => {
            let host = decoded.split('/').next().unwrap_or("");
            let host = host.rsplit('@').next().unwrap_or(host);
            // Porta padrão do serviço é bastidor; outra porta é
            // parte do endereço e fica.
            let host = host
                .strip_suffix(":631")
                .or_else(|| host.strip_suffix(":9100"))
                .unwrap_or(host);
            host.to_string()
        }
        _ => decoded.trim_matches('/').to_string(),
    };
    let address = address.trim().to_string();
    (!address.is_empty()).then_some(address)
}

/// Driver legível a partir da interface anunciada: nome do
/// arquivo sem caminho nem extensão; "everywhere" é a
/// impressora que dispensa driver. Arquivo com o nome da fila
/// não diz nada além do modelo e fica fora.
fn readable_driver(interface: &str, printer: &str) -> Option<String> {
    let interface = interface.trim();
    if interface.eq_ignore_ascii_case("everywhere") {
        return Some(tr("Built-in (no driver needed)"));
    }
    let base = interface.rsplit('/').next().unwrap_or(interface);
    let base = base
        .strip_suffix(".ppd")
        .or_else(|| base.strip_suffix(".PPD"))
        .unwrap_or(base)
        .trim();
    if base.is_empty() || base.eq_ignore_ascii_case(printer) {
        return None;
    }
    Some(base.replace(['_', '-'], " "))
}

/// Estado simples a partir da primeira linha do `lpstat -l`.
fn readable_state(first_line: &str) -> Option<String> {
    let lower = first_line.to_ascii_lowercase();
    if lower.contains("now printing") || lower.contains("is printing") {
        Some(tr("Printing"))
    } else if lower.contains("disabled") || lower.contains("paused") {
        Some(tr("Paused"))
    } else if lower.contains("idle") {
        Some(tr("Ready"))
    } else {
        None
    }
}

/// Lê o `lpstat -l -p <fila>`: descrição (modelo), localização,
/// conexão (endereço), interface (driver) e estado.
pub fn parse_printer_system_info(output: &str, printer: &str) -> PrinterSystemInfo {
    let mut info = PrinterSystemInfo::default();
    for line in output.lines() {
        let line = line.trim();
        if info.state.is_none() && line.starts_with("printer ") {
            info.state = readable_state(line);
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        if value.is_empty() {
            continue;
        }
        match key.trim() {
            "Description" => info.model = Some(value.to_string()),
            "Location" => info.location = Some(value.to_string()),
            "Connection" => info.address = readable_address(value),
            "Interface" => info.driver = readable_driver(value, printer),
            _ => {}
        }
    }
    // Descrição igual ao nome da fila não acrescenta modelo.
    if info
        .model
        .as_deref()
        .is_some_and(|model| model.eq_ignore_ascii_case(printer))
    {
        info.model = None;
    }
    info
}

#[cfg(test)]
mod tests {
    use super::*;

    // Saída fiel de fila PPD (Brother) misturada com IPP.
    const BROTHER: &str = "\
PageSize/Media Size: *A4 Letter Legal\n\
BRDuplex/Two-Sided: DuplexTumble *DuplexNoTumble None\n\
BRInputSlot/Paper Source: AutoSelect *Tray1 Tray2 Manual\n\
BRMediaType/Media Type: *Plain Glossy Envelope\n\
BRPrintQuality/Print Quality: Draft *Normal High\n\
ColorModel/Color Mode: Gray *RGB\n\
Resolution/Resolution: 300dpi *600dpi 1200dpi\n\
BRStaple/Staple: *None TopLeft\n\
UmaSo/Only: *Solo\n\
Estranha/Weird: *ok valor;ruim outro\n";

    #[test]
    fn announced_options_skip_what_the_dialog_already_has() {
        let options = parse_printer_options(BROTHER);
        let names: Vec<&str> = options.iter().map(|option| option.name.as_str()).collect();
        // Papel, duplex e cor já estão no diálogo; opção de um
        // valor só não é escolha.
        assert_eq!(
            names,
            [
                "BRInputSlot",
                "BRMediaType",
                "BRPrintQuality",
                "Resolution",
                "BRStaple",
                "Estranha"
            ]
        );
        let slot = &options[0];
        assert_eq!(slot.default, "Tray1");
        assert_eq!(slot.values, ["AutoSelect", "Tray1", "Tray2", "Manual"]);
        // Valor fora do formato seguro não entra.
        assert_eq!(options[5].values, ["ok", "outro"]);
    }

    #[test]
    fn known_labels_are_simple_and_unknown_come_as_announced() {
        let options = parse_printer_options(BROTHER);
        assert_eq!(option_label(&options[0]), "Paper source");
        assert_eq!(option_label(&options[1]), "Paper type");
        assert_eq!(option_label(&options[2]), "Print quality");
        assert_eq!(option_label(&options[5]), "Weird");
        assert_eq!(value_label("AutoSelect"), "Automatic");
        assert_eq!(value_label("Tray2"), "Tray 2");
        assert_eq!(value_label("Manual"), "Manual feed");
        assert_eq!(value_label("Plain"), "Plain paper");
        assert_eq!(value_label("600dpi"), "600dpi");
        assert_eq!(value_label("TopLeft"), "TopLeft");
    }

    #[test]
    fn system_info_is_read_in_plain_language() {
        let output = "printer Escritorio is idle.  enabled since today\n\
\tDescription: Brother DCP-L2540DW\n\
\tLocation: Sala de estudos\n\
\tConnection: ipp://192.168.0.10:631/ipp/print\n\
\tInterface: /etc/cups/ppd/Brother_DCP-L2540DW.ppd\n";
        let info = parse_printer_system_info(output, "Escritorio");
        assert_eq!(info.model.as_deref(), Some("Brother DCP-L2540DW"));
        assert_eq!(info.state.as_deref(), Some("Ready"));
        assert_eq!(info.location.as_deref(), Some("Sala de estudos"));
        assert_eq!(info.address.as_deref(), Some("192.168.0.10"));
        assert_eq!(info.driver.as_deref(), Some("Brother DCP L2540DW"));
        // USB sem série, driverless e descrição = nome da fila.
        let usb = "printer Casa now printing Casa-9.  enabled since today\n\
\tDescription: Casa\n\
\tConnection: usb://Brother/DCP-L2540DW?serial=XYZ\n\
\tInterface: everywhere\n";
        let info = parse_printer_system_info(usb, "Casa");
        assert_eq!(info.model, None);
        assert_eq!(info.state.as_deref(), Some("Printing"));
        assert_eq!(info.address.as_deref(), Some("Brother DCP-L2540DW"));
        assert_eq!(info.driver.as_deref(), Some("Built-in (no driver needed)"));
    }

    #[test]
    fn choices_are_cleaned_before_sending() {
        let choices = vec![
            ("BRInputSlot".to_string(), "Tray2".to_string()),
            ("BRInputSlot".to_string(), "Manual".to_string()),
            ("Duplex".to_string(), "None".to_string()),
            ("Ruim;Nome".to_string(), "x".to_string()),
            ("BRMediaType".to_string(), "Glossy".to_string()),
        ];
        assert_eq!(
            clean_choices(&choices),
            [
                ("BRInputSlot".to_string(), "Tray2".to_string()),
                ("BRMediaType".to_string(), "Glossy".to_string()),
            ]
        );
    }
}
