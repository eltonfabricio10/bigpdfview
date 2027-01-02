//! Opções que a impressora anuncia (`lpoptions -l`): origem do
//! papel, tipo de papel, qualidade e o que mais a fila oferecer.
//! Todas as válidas aparecem, inclusive as de um valor só. O que
//! o diálogo já controla (na aba Página: papel, cor, frente e
//! verso, cópias; na aba de opções: orientação, escala e afins)
//! aparece espelhado e desabilitado:
//! visível como no qpdfview, sem um segundo controle brigando
//! pela mesma escolha. Conhecido ganha nome simples traduzido; o
//! resto aparece como a impressora anunciou, sem inventar
//! tradução. Nada filtrado: até geometria interna da fila
//! aparece, desabilitada e nunca enviada.

use crate::i18n::{tr, trf};

/// Uma opção anunciada: nome que o CUPS entende, descrição como
/// veio, valores possíveis e o padrão da fila (marcado com `*`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrinterOption {
    pub name: String,
    pub description: String,
    pub values: Vec<String>,
    pub default: String,
    /// O diálogo já controla esta escolha (aba Página ou
    /// controles menos usados da aba de opções): na lista
    /// anunciada ela só espelha o valor atual, desabilitada,
    /// e nunca viaja como opção avançada duplicada.
    pub controlled_in_dialog: bool,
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

/// Opção que o diálogo já cobre em controle próprio: entra
/// na lista anunciada só espelhada, nunca como escolha nova.
pub fn controlled_in_dialog(name: &str) -> bool {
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

/// Geometria interna/formato do trabalho: aparece como tudo
/// que a fila anuncia, mas desabilitada e nunca enviada —
/// quem decide é a fila, não a pessoa.
fn internal_only(name: &str) -> bool {
    matches!(
        normalized_name(name).as_str(),
        "pageregion" | "imageablearea" | "paperdimension" | "hwmargins" | "documentformat"
    )
}

/// Lê a saída do `lpoptions -p <fila> -l`:
/// `Nome/Descrição: valor *padrão valor`. Nada filtrado:
/// duplicada do diálogo, valor único, geometria interna e
/// nome/valor fora do formato seguro aparecem também — os
/// que não podem viajar como `-o nome=valor` nascem
/// desabilitados (controlados), nunca escondidos.
pub fn parse_printer_options(output: &str) -> Vec<PrinterOption> {
    let mut options = Vec::new();
    for line in output.lines() {
        // Com descrição (`Nome/Descrição: valores`) ou sem
        // (`Nome: valores`).
        let (name, description, values) = match line.split_once('/') {
            Some((name, rest)) => match rest.split_once(':') {
                Some((description, values)) => (name, description, values),
                None => continue,
            },
            None => match line.split_once(':') {
                Some((name, values)) => (name, "", values),
                None => continue,
            },
        };
        let name = name.trim();
        if name.is_empty()
            || options
                .iter()
                .any(|option: &PrinterOption| option.name == name)
        {
            continue;
        }
        let mut parsed: Vec<String> = Vec::new();
        let mut default = String::new();
        for raw in values.split_whitespace() {
            let (is_default, value) = match raw.strip_prefix('*') {
                Some(value) => (true, value),
                None => (false, raw),
            };
            if value.is_empty() || parsed.iter().any(|seen| seen == value) {
                continue;
            }
            if is_default {
                default = value.to_string();
            }
            parsed.push(value.to_string());
        }
        if default.is_empty() {
            default = parsed.first().cloned().unwrap_or_default();
        }
        // Só viaja escolha segura e da pessoa: interna da fila
        // ou fora do formato seguro aparece desabilitada.
        let sendable = is_safe_option_part(name)
            && !internal_only(name)
            && parsed.iter().all(|value| is_safe_option_part(value));
        options.push(PrinterOption {
            name: name.to_string(),
            description: description.trim().to_string(),
            values: parsed,
            default,
            controlled_in_dialog: controlled_in_dialog(name) || !sendable,
        });
    }
    options
}

/// Opção de tipo de papel, em qualquer nome que a fila use
/// (`media-type`, `CnMediaType`, `BRMediaType`…).
fn is_paper_type_option(name: &str) -> bool {
    let name = normalized_name(name);
    name.contains("mediatype") || name.contains("papertype")
}

/// Rótulo simples da opção: conhecido traduzido, resto como veio.
pub fn option_label(option: &PrinterOption) -> String {
    let name = normalized_name(&option.name);
    if name.contains("inputslot") || name.contains("papersource") || name == "mediasource" {
        tr("Paper source")
    } else if is_paper_type_option(&option.name) {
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

/// Rótulo do valor no contexto da opção: tipo de papel tem
/// vocabulário próprio (IPP, Canon, Epson, HP, Brother…), e
/// valor igual em outra opção quer dizer outra coisa — `COLOR`
/// no tipo de papel é papel colorido, não impressão em cores.
/// Só o rótulo muda; o valor enviado é o anunciado, intacto.
pub fn option_value_label(option: &PrinterOption, value: &str) -> String {
    if is_paper_type_option(&option.name) {
        if let Some(label) = paper_type_label(value) {
            return label;
        }
    }
    value_label(value)
}

/// Nome simples traduzido do tipo de papel anunciado, ou
/// `None` para o que não se conhece (aparece como veio).
/// Variante numerada do fabricante (`PlainPaper2`, `HEAVY1`,
/// `COLOR1`) ganha o número depois do nome simples.
fn paper_type_label(value: &str) -> Option<String> {
    let normalized = normalized_name(value);
    if let Some(label) = paper_type_base_label(&normalized) {
        return Some(label);
    }
    let base = normalized.trim_end_matches(|c: char| c.is_ascii_digit());
    let number = &normalized[base.len()..];
    // Sufixo de gramatura da Canon (`PlainPaperL`, `HEAVYL`).
    let base = base.strip_suffix('l').unwrap_or(base);
    let label = paper_type_base_label(base)?;
    if number.is_empty() {
        Some(label)
    } else {
        Some(trf(
            "{label} {number}",
            &[("label", label), ("number", number.to_string())],
        ))
    }
}

fn paper_type_base_label(normalized: &str) -> Option<String> {
    let label = match normalized {
        "plain" | "plainpaper" | "normalpaper" | "stationery" | "standard" => tr("Plain paper"),
        "glossy" | "glossypaper" | "brochureglossy" => tr("Glossy paper"),
        "premiumglossy" | "ultraglossy" | "glossygold" | "plusglossy" => tr("Premium glossy paper"),
        "matte" | "mattepaper" | "brochurematte" => tr("Matte paper"),
        "premiummatte" | "fineartpremiummatte" => tr("Premium matte paper"),
        "doublesidedmatte" | "mattedoublesided" => tr("Double-sided matte paper"),
        "photo" | "photopaper" => tr("Photo paper"),
        // Como a fila anuncia, sozinho: "Fotográfico".
        "photographic" => tr("Photographic"),
        "photographicglossy" | "glossyphoto" | "glossyphotopaper" | "photoglossy" => {
            tr("Glossy photo paper")
        }
        "photographichighgloss" | "highgloss" | "highglossphoto" => tr("High-gloss photo paper"),
        "photographicsemigloss"
        | "semigloss"
        | "semiglossy"
        | "semiglossphoto"
        | "plussemigloss" => tr("Semi-gloss photo paper"),
        "photographicsatin" | "satin" | "luster" | "proluster" | "satinphoto" => {
            tr("Satin photo paper")
        }
        "photographicmatte" | "mattephoto" | "mattephotopaper" | "photomatte" => {
            tr("Matte photo paper")
        }
        "photographicfilm" | "photofilm" => tr("Photo film"),
        "photographicfilmglossy" | "glossyphotofilm" => tr("Glossy photo film"),
        "photographicfilmmatte" | "mattephotofilm" => tr("Matte photo film"),
        "backprintfilm" => tr("Back-print film"),
        "recycled" | "recycledpaper" | "stationeryrecycled" => tr("Recycled paper"),
        "envelope" | "envelopes" | "envelopeplain" => tr("Envelope"),
        "envelopewindow" => tr("Window envelope"),
        "envthick" | "thickenvelope" => tr("Thick envelope"),
        "envthin" | "thinenvelope" => tr("Thin envelope"),
        "medicineenvelope" | "pharmacyenvelope" => tr("Pharmacy envelope"),
        "labels" | "label" => tr("Labels"),
        "glossylabel" | "glossylabels" => tr("Glossy labels"),
        "mattelabel" | "mattelabels" => tr("Matte labels"),
        "sticker" | "stickers" | "photosticker" | "photostickers" => tr("Stickers"),
        "cardstock"
        | "card"
        | "thick"
        | "thickpaper"
        | "thickerpaper"
        | "heavy"
        | "heavypaper"
        | "stationeryheavyweight"
        | "heavyweight" => tr("Thick paper"),
        "thin" | "thinpaper" | "light" | "lightpaper" | "stationerylightweight" | "lightweight" => {
            tr("Thin paper")
        }
        "transparency" | "ohp" | "transparent" => tr("Transparency"),
        "stationerycoated" | "coated" | "coatedpaper" | "mattecoated" => tr("Coated paper"),
        "stationeryinkjet" | "inkjet" | "inkjetpaper" => tr("Inkjet paper"),
        "highres" | "highresolution" | "highresolutionpaper" => tr("High-resolution paper"),
        "stationerypreprinted" | "preprinted" | "preprintedpaper" => tr("Preprinted paper"),
        "stationeryletterhead" | "letterhead" | "lhead" | "lheadheavy" | "lheadplain" => {
            tr("Letterhead")
        }
        "stationerybond" | "bond" | "bondpaper" => tr("Bond paper"),
        "color" | "colorpaper" | "colouredpaper" | "coloredpaper" => tr("Color paper"),
        "postcard" | "ijpostcard" | "inkjetpostcard" => tr("Postcard"),
        "ijglossypostcard" | "glossypostcard" | "inkjetglossypostcard" => tr("Glossy postcard"),
        "hagaki" => tr("Hagaki postcard"),
        "inkjethagaki" | "ijhagaki" => tr("Inkjet hagaki postcard"),
        "greetingcard" | "greetingcards" => tr("Greeting card"),
        "continuous" => tr("Continuous paper"),
        "continuouslong" => tr("Long continuous paper"),
        "continuousshort" => tr("Short continuous paper"),
        "tabstock" | "precuttabs" | "fullcuttabs" | "tabs" | "divider" | "dividers" => {
            tr("Tab paper")
        }
        "multipartform" => tr("Multi-part form"),
        "multilayer" => tr("Multi-layer paper"),
        "screen" | "screenpaged" => tr("Screen film"),
        "roll" | "rollpaper" => tr("Roll paper"),
        "disc" | "cddvd" | "printabledisc" => tr("Printable disc"),
        "discglossy" | "cddvdglossy" | "glossyprintabledisc" => tr("Glossy printable disc"),
        "canvas" => tr("Canvas"),
        "fineart" | "fineartpaper" | "otherfineart" | "otherfineartpaper" => tr("Fine art paper"),
        "rough" | "roughpaper" => tr("Rough paper"),
        "vellum" | "vellumpaper" => tr("Vellum paper"),
        "prepunched" | "prepunchedpaper" => tr("Pre-punched paper"),
        "tracing" | "tracingpaper" => tr("Tracing paper"),
        "japanese" | "japanesepaper" | "washi" => tr("Japanese paper"),
        "synpp" | "synpes" | "synthetic" | "syntheticpaper" => tr("Synthetic paper"),
        "magnetic" | "magneticpaper" => tr("Magnetic paper"),
        "waterproof" | "waterresistant" | "waterresistantpaper" => tr("Water-resistant paper"),
        "texture" | "textured" | "texturepaper" | "texturedpaper" => tr("Textured paper"),
        "board" | "boardpaper" | "popboard" => tr("Board paper"),
        "deliveryslip" => tr("Delivery slip"),
        "professional" | "professionalpaper" => tr("Professional paper"),
        "custom" | "custompaper" => tr("Custom"),
        "other" => tr("Other"),
        _ => return None,
    };
    Some(label)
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
        "reverseportrait" => tr("Portrait upside down"),
        "reverselandscape" => tr("Landscape upside down"),
        "faceup" => tr("Face up"),
        "facedown" => tr("Face down"),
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
            || controlled_in_dialog(name)
            || internal_only(name)
            || cleaned.iter().any(|(seen, _)| seen == name)
        {
            continue;
        }
        cleaned.push((name.clone(), value.clone()));
    }
    cleaned
}

/// O que o sistema sabe da impressora além das opções: modelo,
/// estado, localização, conexão, endereço e driver, em linguagem
/// simples.
/// Campo que o sistema não anuncia fica fora.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PrinterSystemInfo {
    pub model: Option<String>,
    pub state: Option<String>,
    pub location: Option<String>,
    pub connection: Option<String>,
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
            (tr("Connection"), &self.connection),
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
pub(crate) fn readable_address(uri: &str) -> Option<String> {
    let (scheme, rest) = uri.split_once("://")?;
    let rest = rest.split(['?', '#']).next().unwrap_or(rest);
    let decoded = rest.replace("%20", " ");
    let address = match scheme {
        // Fila gerenciada de outra: o "endereço" é o nome da
        // própria fila, não diz onde a impressora está.
        "implicitclass" => return None,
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

/// Tipo de conexão em linguagem simples, pelo esquema do
/// endereço que o sistema anuncia: cabo USB, rede ou outra.
/// Sem esquema reconhecível (fila temporária gerenciada,
/// "direct" antigo) não se inventa tipo nenhum: a linha some.
pub(crate) fn readable_connection(uri: &str) -> Option<String> {
    let (scheme, _) = uri.split_once("://")?;
    match scheme.to_ascii_lowercase().as_str() {
        "usb" => Some("USB".to_string()),
        "ipp" | "ipps" | "http" | "https" | "socket" | "lpd" | "dnssd" | "smb" => {
            Some(tr("Network"))
        }
        "implicitclass" => None,
        "" => None,
        _ => Some(tr("Other")),
    }
}

/// Driver legível a partir da interface anunciada: nome de
/// exibição ("Canon Printer, driverless, 2.1.1") aparece
/// exatamente como anunciado; nome de arquivo perde caminho
/// e extensão; "everywhere" sozinho é a impressora que
/// dispensa driver, sem nome anunciado para mostrar. Arquivo
/// com o nome da fila não diz nada além do modelo e fica fora.
pub(crate) fn readable_driver(interface: &str, printer: &str) -> Option<String> {
    let interface = interface.trim();
    if interface.eq_ignore_ascii_case("everywhere") {
        return Some(tr("Built-in (no driver needed)"));
    }
    if interface.contains([' ', ',']) && !interface.contains('/') {
        return Some(interface.chars().take(120).collect());
    }
    let base = interface.rsplit('/').next().unwrap_or(interface);
    if base.eq_ignore_ascii_case("everywhere") {
        return Some(tr("Built-in (no driver needed)"));
    }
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
/// endereço, interface (driver) e estado. O CUPS atual chama o
/// endereço de "Device URI"; o antigo, de "Connection" (que às
/// vezes traz só "direct", sem endereço nenhum).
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
            "Device URI" | "Connection" => {
                if info.address.is_none() {
                    info.address = readable_address(value);
                }
                if info.connection.is_none() {
                    info.connection = readable_connection(value);
                }
            }
            "Interface" => info.driver = readable_driver(value, printer),
            _ => {}
        }
    }
    // Modelo sempre que anunciado, mesmo igual ao nome da fila:
    // sumir com a linha fazia a segunda impressora parecer sem
    // modelo na aba de opções.
    info
}

/// Atributos da fila (`lpoptions -p <fila>`, sem `-l`):
/// `printer-make-and-model='...' printer-location='...'
/// device-uri=... printer-state=3`. É a fonte que anuncia o
/// modelo em qualquer fila, padrão ou não; completa o que o
/// `lpstat -l` não trouxe. O driver, quando anunciado, vem em
/// `ppd-name`.
pub fn parse_printer_attributes(output: &str, printer: &str) -> PrinterSystemInfo {
    let mut info = PrinterSystemInfo::default();
    for (key, value) in attribute_pairs(output) {
        let value = value.trim();
        if value.is_empty() {
            continue;
        }
        match key.as_str() {
            "printer-make-and-model" => info.model = Some(value.to_string()),
            "printer-info" => {
                info.model.get_or_insert_with(|| value.to_string());
            }
            "printer-location" => info.location = Some(value.to_string()),
            "device-uri" => {
                info.address = readable_address(value);
                info.connection = readable_connection(value);
            }
            "ppd-name" => info.driver = readable_driver(value, printer),
            "printer-state" => {
                info.state = match value {
                    "3" => Some(tr("Ready")),
                    "4" => Some(tr("Printing")),
                    "5" => Some(tr("Paused")),
                    _ => None,
                }
            }
            _ => {}
        }
    }
    info
}

/// Endereço da fila pelo `lpstat -v <fila>`:
/// `device for Canon: dnssd://Canon%20G4010...`. É a fonte do
/// endereço que vale para qualquer fila — padrão, segunda ou
/// temporária — mesmo quando os atributos não o anunciam.
pub fn parse_device_address(output: &str, printer: &str) -> Option<String> {
    parse_device_uri(output, printer).and_then(|uri| readable_address(&uri))
}

/// Tipo de conexão pelo mesmo `lpstat -v <fila>`.
pub fn parse_device_connection(output: &str, printer: &str) -> Option<String> {
    parse_device_uri(output, printer).and_then(|uri| readable_connection(&uri))
}

fn parse_device_uri(output: &str, printer: &str) -> Option<String> {
    output.lines().find_map(|line| {
        let rest = line.trim().strip_prefix("device for ")?;
        let (name, uri) = rest.split_once(": ")?;
        (name.trim() == printer).then(|| uri.trim().to_string())
    })
}

/// Driver pelo nome que o arquivo da fila anuncia
/// (`*NickName: "Canon Printer, driverless, 2.1.1"`), exatamente
/// como anunciado — inclusive quando o nome diz que a fila
/// dispensa driver; o genérico "embutido" só entra quando
/// ninguém anuncia nome nenhum.
pub fn parse_ppd_driver(ppd: &str) -> Option<String> {
    for line in ppd.lines() {
        let Some(rest) = line.trim().strip_prefix("*NickName:") else {
            continue;
        };
        let name = rest.trim().trim_matches('"').trim();
        if name.is_empty() || name.chars().any(char::is_control) {
            return None;
        }
        return Some(name.chars().take(120).collect());
    }
    None
}

/// Driver da fila permanente no arquivo que o sistema guarda
/// dela. Nome de fila com caminho não entra; arquivo que não
/// dá para ler (fila temporária, permissão) só não completa.
pub fn queue_ppd_driver(printer: &str) -> Option<String> {
    use std::io::Read;
    if printer.is_empty()
        || printer.len() > 128
        || !printer
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        || printer.starts_with('.')
    {
        return None;
    }
    let mut file = std::fs::File::open(format!("/etc/cups/ppd/{printer}.ppd")).ok()?;
    // O nome fica no começo do arquivo; não precisa ler tudo.
    let mut head = Vec::new();
    file.by_ref().take(256 * 1024).read_to_end(&mut head).ok()?;
    parse_ppd_driver(&String::from_utf8_lossy(&head))
}

/// Pares `chave=valor` com valor entre aspas simples quando tem
/// espaço (formato do `lpoptions` sem `-l`).
fn attribute_pairs(output: &str) -> Vec<(String, String)> {
    let mut pairs = Vec::new();
    let mut rest = output.trim();
    while let Some((key, after)) = rest.split_once('=') {
        let key = key.trim().rsplit(char::is_whitespace).next().unwrap_or("");
        let after = after.trim_start();
        let (value, tail) = if let Some(quoted) = after.strip_prefix('\'') {
            match quoted.split_once('\'') {
                Some((value, tail)) => (value, tail),
                None => (quoted, ""),
            }
        } else {
            match after.split_once(char::is_whitespace) {
                Some((value, tail)) => (value, tail),
                None => (after, ""),
            }
        };
        if !key.is_empty() {
            pairs.push((key.to_string(), value.to_string()));
        }
        rest = tail.trim_start();
        if rest.is_empty() {
            break;
        }
    }
    pairs
}

impl PrinterSystemInfo {
    /// Completa os campos que faltam com outra fonte anunciada,
    /// sem trocar o que já veio.
    pub fn fill_missing(&mut self, other: PrinterSystemInfo) {
        self.model = self.model.take().or(other.model);
        self.state = self.state.take().or(other.state);
        self.location = self.location.take().or(other.location);
        self.connection = self.connection.take().or(other.connection);
        self.address = self.address.take().or(other.address);
        // Nome de driver anunciado ganha do genérico "embutido"
        // de outra fonte ("everywhere" sem nome): o cartão
        // mostra "Canon Printer, driverless, 2.1.1", não o
        // genérico, quando alguma fonte anuncia o nome.
        let generic = tr("Built-in (no driver needed)");
        self.driver = match (self.driver.take(), other.driver) {
            (Some(current), Some(announced)) if current == generic && announced != generic => {
                Some(announced)
            }
            (current, announced) => current.or(announced),
        };
    }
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
    fn announced_options_all_show_and_dialog_ones_are_mirrored() {
        let options = parse_printer_options(BROTHER);
        let names: Vec<&str> = options.iter().map(|option| option.name.as_str()).collect();
        // Todas aparecem, inclusive papel, duplex, cor e a de
        // um valor só; quem o diálogo controla vem marcado
        // para espelhar desabilitado, sem duplicar.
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
            .filter(|option| option.controlled_in_dialog)
            .map(|option| option.name.as_str())
            .collect();
        assert_eq!(mirrored, ["PageSize", "BRDuplex", "ColorModel", "Estranha"]);
        let slot = &options[2];
        assert_eq!(slot.default, "Tray1");
        assert_eq!(slot.values, ["AutoSelect", "Tray1", "Tray2", "Manual"]);
        // Valor fora do formato seguro aparece também, com a
        // opção desabilitada (nunca viaja no envio).
        assert_eq!(options[9].values, ["ok", "valor;ruim", "outro"]);
        assert!(options[9].controlled_in_dialog);
    }

    #[test]
    fn nothing_announced_is_filtered_out() {
        // Geometria interna, formato do trabalho, sem descrição
        // e sem valor: tudo aparece; o que não pode viajar
        // nasce desabilitado.
        let output = "PageRegion/Page Region: *A4 Letter\n\
ImageableArea/Imageable Area: *0 0 595 842\n\
document-format/Document Format: *application/pdf text/plain\n\
SemDescricao: *um dois\n\
SemValor/Vazio:\n";
        let options = parse_printer_options(output);
        let names: Vec<&str> = options.iter().map(|option| option.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "PageRegion",
                "ImageableArea",
                "document-format",
                "SemDescricao",
                "SemValor"
            ]
        );
        assert!(options[0].controlled_in_dialog);
        assert!(options[1].controlled_in_dialog);
        assert!(options[2].controlled_in_dialog);
        assert_eq!(options[2].values, ["application/pdf", "text/plain"]);
        assert!(!options[3].controlled_in_dialog);
        assert!(options[4].values.is_empty());
        // E nada disso vaza para o envio.
        let choices: Vec<(String, String)> = options
            .iter()
            .map(|option| (option.name.clone(), option.default.clone()))
            .collect();
        assert_eq!(
            clean_choices(&choices),
            [("SemDescricao".to_string(), "um".to_string())]
        );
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
        assert!(!options[0].controlled_in_dialog);
        assert!(!options[1].controlled_in_dialog);
        assert!(options[2].controlled_in_dialog);
        assert!(!options[3].controlled_in_dialog);
        assert!(options[4].controlled_in_dialog);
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
    fn paper_types_all_show_translated_and_sent_name_stays() {
        // Tipo de papel escapava em inglês: IPP anuncia
        // `photographic-glossy`, Canon `GlossyGold`/`COLOR1`,
        // Brother `EnvThick`… Todos ganham nome simples, e o
        // valor que viaja continua o anunciado, intacto.
        let output = "media-type/Media Type: *stationery stationery-coated \
photographic photographic-glossy photographic-semi-gloss photographic-matte envelope-window \
cardstock hagaki\n\
CnMediaType/Media Type: *PlainPaper GlossyGold SemiGloss MattePhoto COLOR1 \
HEAVY2 PlainPaperL GreetingCard\n\
BRMediaType/Media Type: *Plain EnvThick EnvThin RecycledPaper\n";
        let options = parse_printer_options(output);
        let labels: Vec<Vec<String>> = options
            .iter()
            .map(|option| {
                option
                    .values
                    .iter()
                    .map(|value| option_value_label(option, value))
                    .collect()
            })
            .collect();
        assert_eq!(
            labels[0],
            [
                "Plain paper",
                "Coated paper",
                "Photographic",
                "Glossy photo paper",
                "Semi-gloss photo paper",
                "Matte photo paper",
                "Window envelope",
                "Thick paper",
                "Hagaki postcard"
            ]
        );
        assert_eq!(
            labels[1],
            [
                "Plain paper",
                "Premium glossy paper",
                "Semi-gloss photo paper",
                "Matte photo paper",
                "Color paper 1",
                "Thick paper 2",
                "Plain paper",
                "Greeting card"
            ]
        );
        assert_eq!(
            labels[2],
            [
                "Plain paper",
                "Thick envelope",
                "Thin envelope",
                "Recycled paper"
            ]
        );
        // `COLOR` fora do tipo de papel continua sendo cor de
        // impressão, e o envio leva o nome anunciado.
        assert_eq!(value_label("color"), "In color");
        let choices: Vec<(String, String)> = options
            .iter()
            .map(|option| (option.name.clone(), option.values[1].clone()))
            .collect();
        assert_eq!(
            clean_choices(&choices),
            [
                ("media-type".to_string(), "stationery-coated".to_string()),
                ("CnMediaType".to_string(), "GlossyGold".to_string()),
                ("BRMediaType".to_string(), "EnvThick".to_string()),
            ]
        );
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
        assert_eq!(info.connection.as_deref(), Some("Network"));
        assert_eq!(info.address.as_deref(), Some("192.168.0.10"));
        assert_eq!(info.driver.as_deref(), Some("Brother DCP L2540DW"));
        // CUPS atual: endereço em "Device URI", sem linha de
        // interface — era assim que endereço e driver sumiam
        // da Canon e da segunda fila.
        let modern = "printer Canon is idle.  enabled since today\n\
\tDescription: Canon G4010 series\n\
\tLocation: \n\
\tDevice URI: dnssd://Canon%20G4010%20series._ipp._tcp.local/?uuid=abc\n\
\tAlerts: none\n";
        let info = parse_printer_system_info(modern, "Canon");
        assert_eq!(info.model.as_deref(), Some("Canon G4010 series"));
        assert_eq!(
            info.address.as_deref(),
            Some("Canon G4010 series._ipp._tcp.local")
        );
        assert_eq!(info.connection.as_deref(), Some("Network"));
        assert_eq!(info.driver, None);
        // Endereço pelo `lpstat -v`, qualquer fila; fila
        // gerenciada de outra não inventa endereço.
        assert_eq!(
            parse_device_address(
                "device for Segunda: ipp://192.168.0.20:631/ipp/print\n",
                "Segunda"
            )
            .as_deref(),
            Some("192.168.0.20")
        );
        assert_eq!(
            parse_device_address("device for Segunda: implicitclass://Segunda/\n", "Segunda"),
            None
        );
        // Conexão pelo mesmo `lpstat -v`: rede, USB, outra e
        // fila gerenciada sem tipo inventado.
        assert_eq!(
            parse_device_connection(
                "device for Segunda: socket://192.168.0.20:9100\n",
                "Segunda"
            )
            .as_deref(),
            Some("Network")
        );
        assert_eq!(
            parse_device_connection("device for Casa: usb://Brother/DCP?serial=X\n", "Casa")
                .as_deref(),
            Some("USB")
        );
        assert_eq!(
            parse_device_connection("device for Velha: parallel:/dev/lp0\n", "Velha"),
            None
        );
        assert_eq!(
            parse_device_connection("device for Velha: parallel://dev/lp0\n", "Velha").as_deref(),
            Some("Other")
        );
        assert_eq!(
            parse_device_connection("device for Segunda: implicitclass://Segunda/\n", "Segunda"),
            None
        );
        // Driver pelo nome no arquivo da fila, exatamente como
        // anunciado — inclusive o "driverless" da Canon do
        // Elton, que antes virava o genérico "embutido".
        assert_eq!(
            parse_ppd_driver("*NickName: \"Canon Printer, driverless, 2.1.1\"\n").as_deref(),
            Some("Canon Printer, driverless, 2.1.1")
        );
        assert_eq!(
            parse_ppd_driver("*NickName: \"Canon G4010 series - IPP Everywhere\"\n").as_deref(),
            Some("Canon G4010 series - IPP Everywhere")
        );
        assert_eq!(
            parse_ppd_driver("*NickName: \"Canon G4010 series CUPS+Gutenprint\"\n").as_deref(),
            Some("Canon G4010 series CUPS+Gutenprint")
        );
        // USB sem série, driverless e descrição = nome da fila:
        // modelo aparece mesmo assim, sempre que anunciado.
        let usb = "printer Casa now printing Casa-9.  enabled since today\n\
\tDescription: Casa\n\
\tConnection: usb://Brother/DCP-L2540DW?serial=XYZ\n\
\tInterface: everywhere\n";
        let info = parse_printer_system_info(usb, "Casa");
        assert_eq!(info.model.as_deref(), Some("Casa"));
        assert_eq!(info.state.as_deref(), Some("Printing"));
        assert_eq!(info.connection.as_deref(), Some("USB"));
        assert_eq!(info.address.as_deref(), Some("Brother DCP-L2540DW"));
        assert_eq!(info.driver.as_deref(), Some("Built-in (no driver needed)"));
    }

    #[test]
    fn attributes_announce_model_for_any_queue() {
        // Segunda impressora, não a padrão: o `lpstat -l` trouxe
        // só o estado; os atributos anunciam modelo, localização,
        // endereço e estado, e completam sem trocar o que veio.
        let attributes = "copies=1 device-uri=ipp://192.168.0.20:631/ipp/print \
finishings=3 printer-info='HP LaserJet Pro' printer-is-accepting-jobs=true \
printer-location='Quarto' printer-make-and-model='HP LaserJet Pro M404dn' \
printer-state=3 printer-state-reasons=none";
        let mut info =
            parse_printer_system_info("printer Segunda is idle.  enabled since today\n", "Segunda");
        assert_eq!(info.model, None);
        info.fill_missing(parse_printer_attributes(attributes, "Segunda"));
        assert_eq!(info.model.as_deref(), Some("HP LaserJet Pro M404dn"));
        assert_eq!(info.state.as_deref(), Some("Ready"));
        assert_eq!(info.location.as_deref(), Some("Quarto"));
        assert_eq!(info.connection.as_deref(), Some("Network"));
        assert_eq!(info.address.as_deref(), Some("192.168.0.20"));
        // Bandeja de saída traduzida nos dois jeitos de anunciar.
        assert_eq!(value_label("FaceUp"), "Face up");
        assert_eq!(value_label("face-down"), "Face down");
    }

    #[test]
    fn canon_dnssd_card_shows_readable_address_driver_and_network() {
        // Dados reais anunciados na Canon do Elton: URI dnssd
        // com uuid e driver "Canon Printer, driverless, 2.1.1".
        // O cartão mostra endereço legível (sem esquema nem
        // uuid), o nome do driver como anunciado e Rede.
        let mut info = parse_printer_system_info(
            "printer Canon_G4010 is idle.  enabled since today\n\
\tDescription: Canon G4010 series\n\
\tDevice URI: dnssd://Canon%20G4010%20series._ipp._tcp.local/?uuid=00000000-0000-1000-8000-00183d21d732\n",
            "Canon_G4010",
        );
        info.fill_missing(parse_printer_attributes(
            "device-uri=dnssd://Canon%20G4010%20series._ipp._tcp.local/?uuid=00000000-0000-1000-8000-00183d21d732 \
ppd-name='Canon Printer, driverless, 2.1.1' printer-state=3",
            "Canon_G4010",
        ));
        assert_eq!(
            info.address.as_deref(),
            Some("Canon G4010 series._ipp._tcp.local")
        );
        assert_eq!(
            info.driver.as_deref(),
            Some("Canon Printer, driverless, 2.1.1")
        );
        assert_eq!(info.connection.as_deref(), Some("Network"));
        // Genérico de uma fonte ("everywhere") não esconde o
        // nome anunciado por outra.
        let mut generic = parse_printer_attributes("ppd-name=everywhere", "Canon_G4010");
        assert_eq!(
            generic.driver.as_deref(),
            Some("Built-in (no driver needed)")
        );
        generic.fill_missing(PrinterSystemInfo {
            driver: parse_ppd_driver("*NickName: \"Canon Printer, driverless, 2.1.1\"\n"),
            ..Default::default()
        });
        assert_eq!(
            generic.driver.as_deref(),
            Some("Canon Printer, driverless, 2.1.1")
        );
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
