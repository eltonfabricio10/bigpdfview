//! Opções que a impressora anuncia (`lpoptions -l`): origem do
//! papel, tipo de papel, qualidade e o que mais a fila oferecer.
//! Todas as válidas aparecem, inclusive as de um valor só. O que
//! a aba Página já controla (papel, cor, frente e verso,
//! orientação, escala, cópias) aparece espelhado e desabilitado:
//! visível como no qpdfview, sem um segundo controle brigando
//! pela mesma escolha. Conhecido ganha nome simples traduzido; o
//! resto aparece como a impressora anunciou, sem inventar
//! tradução. Geometria interna da fila não é opção da pessoa e
//! fica fora.

use crate::i18n::{tr, trf};

/// Uma opção anunciada: nome que o CUPS entende, descrição como
/// veio, valores possíveis e o padrão da fila (marcado com `*`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrinterOption {
    pub name: String,
    pub description: String,
    pub values: Vec<String>,
    pub default: String,
    /// A aba Página já controla esta escolha: na aba da
    /// impressora ela só espelha o valor atual, desabilitada,
    /// e nunca viaja como opção avançada duplicada.
    pub controlled_on_page_tab: bool,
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

/// Opção que a aba Página já cobre em controle próprio: entra
/// na aba da impressora só espelhada, nunca como escolha nova.
pub fn controlled_on_page_tab(name: &str) -> bool {
    let name = normalized_name(name);
    name.contains("duplex")
        || matches!(
            name.as_str(),
            "sides"
                | "pagesize"
                | "media"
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
        )
}

/// Geometria interna/formato do trabalho: não é opção que a
/// pessoa escolha, então nem espelhada aparece.
fn internal_only(name: &str) -> bool {
    matches!(
        normalized_name(name).as_str(),
        "pageregion" | "imageablearea" | "paperdimension" | "hwmargins" | "documentformat"
    )
}

/// Lê a saída do `lpoptions -p <fila> -l`:
/// `Nome/Descrição: valor *padrão valor`. Opção de um valor só
/// também aparece (é o que a fila oferece, como no qpdfview);
/// nome/valor fora do formato seguro fica fora (nunca vira
/// argumento estranho).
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
        if !is_safe_option_part(name) || internal_only(name) {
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
        if parsed.is_empty() {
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
            controlled_on_page_tab: controlled_on_page_tab(name),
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
    } else if name.contains("colormode") || name.contains("colormodel") {
        tr("Color")
    } else if name.contains("scaling") || name == "fittopage" {
        tr("Scale")
    } else if name.contains("duplex") || name == "sides" {
        tr("Two-sided")
    } else if name == "pagesize" || name == "media" {
        tr("Paper")
    } else if name.contains("orientation") {
        tr("Orientation")
    } else if name == "copies" {
        tr("Copies")
    } else if name == "numberup" {
        tr("Pages per sheet")
    } else if name == "booklet" {
        tr("Booklet")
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
    let normalized = normalized_name(value);
    for prefix in ["tray", "cassette", "drawer"] {
        if let Some(number) = normalized.strip_prefix(prefix) {
            if !number.is_empty() && number.chars().all(|c| c.is_ascii_digit()) {
                return trf("Tray {number}", &[("number", number.to_string())]);
            }
        }
    }
    // Fila IPP anuncia em minúsculas com hífen (`main`,
    // `stationery`, `auto`); PPD anuncia capitalizado. A
    // comparação normalizada traduz os dois jeitos.
    match normalized.as_str() {
        "auto" | "autoselect" | "automatic" => tr("Automatic"),
        "main" | "maintray" => tr("Main tray"),
        "manual" | "manualfeed" | "mp" | "mptray" => tr("Manual feed"),
        "plain" | "plainpaper" | "normalpaper" | "stationery" => tr("Plain paper"),
        "glossy" | "glossypaper" => tr("Glossy paper"),
        "matte" | "mattepaper" => tr("Matte paper"),
        "photo" | "photopaper" => tr("Photo paper"),
        "recycled" => tr("Recycled paper"),
        "envelope" | "envelopes" => tr("Envelope"),
        "labels" | "label" => tr("Labels"),
        "cardstock" | "thick" | "thickpaper" => tr("Thick paper"),
        "thin" | "thinpaper" => tr("Thin paper"),
        "transparency" => tr("Transparency"),
        "draft" => tr("Draft"),
        "normal" => tr("Normal"),
        "high" => tr("High"),
        "best" => tr("Best"),
        "fast" => tr("Fast"),
        "fine" => tr("Fine"),
        "fit" | "fittopage" => tr("Fit to page"),
        "fill" | "fillpage" => tr("Fill page"),
        "color" | "colour" | "rgb" | "cmyk" => tr("In color"),
        "grayscale" | "greyscale" | "gray" | "grey" | "monochrome" | "blackwhite" | "black" => {
            tr("Grayscale")
        }
        "onesided" => tr("One side only"),
        "twosidedlongedge" | "duplexnotumble" => tr("Two-sided (like a book)"),
        "twosidedshortedge" | "duplextumble" => tr("Two-sided (like a pad)"),
        "portrait" => tr("Portrait"),
        "landscape" => tr("Landscape"),
        "none" => tr("None"),
        "true" | "on" | "yes" => tr("On"),
        "false" | "off" | "no" => tr("Off"),
        _ => value.to_string(),
    }
}

/// Escolhas que de fato viajam: seguras, sem repetir nome e sem
/// duplicar o que o diálogo já manda por controle próprio.
pub fn clean_choices(choices: &[(String, String)]) -> Vec<(String, String)> {
    let mut cleaned: Vec<(String, String)> = Vec::new();
    for (name, value) in choices {
        if !is_safe_option_part(name)
            || !is_safe_option_part(value)
            || controlled_on_page_tab(name)
            || internal_only(name)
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
    fn announced_options_all_show_and_page_tab_ones_are_mirrored() {
        let options = parse_printer_options(BROTHER);
        let names: Vec<&str> = options.iter().map(|option| option.name.as_str()).collect();
        // Todas as válidas aparecem, inclusive papel, duplex, cor
        // e a de um valor só; quem a aba Página controla vem
        // marcado para espelhar desabilitado, sem duplicar.
        assert_eq!(
            names,
            [
                "PageSize",
                "BRDuplex",
                "BRInputSlot",
                "BRMediaType",
                "BRPrintQuality",
                "ColorModel",
                "Resolution",
                "BRStaple",
                "UmaSo",
                "Estranha"
            ]
        );
        let mirrored: Vec<&str> = options
            .iter()
            .filter(|option| option.controlled_on_page_tab)
            .map(|option| option.name.as_str())
            .collect();
        assert_eq!(mirrored, ["PageSize", "BRDuplex", "ColorModel"]);
        let slot = &options[2];
        assert_eq!(slot.default, "Tray1");
        assert_eq!(slot.values, ["AutoSelect", "Tray1", "Tray2", "Manual"]);
        // Valor fora do formato seguro não entra.
        assert_eq!(options[9].values, ["ok", "outro"]);
    }

    #[test]
    fn qpdfview_ipp_options_all_show_translated() {
        // A captura de produto no qpdfview: fila IPP anuncia em
        // minúsculas; cor e escala sumiam por duplicarem a aba
        // Página e os valores escapavam da tradução.
        let output = "media-source/Media Source: *main manual\n\
media-type/Media Type: *stationery glossy\n\
print-color-mode/Print Color Mode: *color monochrome\n\
print-quality/Print Quality: draft *normal high\n\
print-scaling/Print Scaling: *auto fit fill none\n";
        let options = parse_printer_options(output);
        assert_eq!(options.len(), 5);
        let labels: Vec<String> = options.iter().map(option_label).collect();
        assert_eq!(
            labels,
            [
                "Paper source",
                "Paper type",
                "Color",
                "Print quality",
                "Scale"
            ]
        );
        assert!(!options[0].controlled_on_page_tab);
        assert!(!options[1].controlled_on_page_tab);
        assert!(options[2].controlled_on_page_tab);
        assert!(!options[3].controlled_on_page_tab);
        assert!(options[4].controlled_on_page_tab);
        assert_eq!(value_label("main"), "Main tray");
        assert_eq!(value_label("stationery"), "Plain paper");
        assert_eq!(value_label("color"), "In color");
        assert_eq!(value_label("monochrome"), "Grayscale");
        assert_eq!(value_label("normal"), "Normal");
        assert_eq!(value_label("auto"), "Automatic");
        assert_eq!(value_label("fit"), "Fit to page");
        assert_eq!(value_label("fill"), "Fill page");
    }

    #[test]
    fn known_labels_are_simple_and_unknown_come_as_announced() {
        let options = parse_printer_options(BROTHER);
        assert_eq!(option_label(&options[2]), "Paper source");
        assert_eq!(option_label(&options[3]), "Paper type");
        assert_eq!(option_label(&options[4]), "Print quality");
        assert_eq!(option_label(&options[9]), "Weird");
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
            ("print-color-mode".to_string(), "monochrome".to_string()),
            ("print-scaling".to_string(), "fill".to_string()),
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
