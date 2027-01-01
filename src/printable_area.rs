//! Área imprimível que cada fila anuncia: margens reais da
//! impressora para cada formato de papel, lidas da consulta ao
//! serviço de impressão (`media-col-database` e afins). É só
//! referência visual: com "Exibir área de impressão" ligado, a
//! prévia desenha o tracejado dessa borda — varia por fila, por
//! formato e às vezes por tipo/origem do papel. Fila que não
//! informa não ganha margem inventada: sem área, o diálogo
//! avisa e nenhum tracejado é desenhado.

use crate::print_history::{percent_encode, push_ipp_attribute, query_cups_ipp};
use crate::printing::PaperSize;

/// Margens que a impressora não imprime, em pontos, na
/// orientação do papel anunciado (largura × altura do formato).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PrintableArea {
    pub left_points: f64,
    pub top_points: f64,
    pub right_points: f64,
    pub bottom_points: f64,
}

impl PrintableArea {
    pub const FULL_SHEET: Self = Self {
        left_points: 0.0,
        top_points: 0.0,
        right_points: 0.0,
        bottom_points: 0.0,
    };

    /// Margens na orientação da folha composta: folha virada em
    /// relação ao papel (paisagem de um formato em pé) gira as
    /// margens junto — o topo da impressora vira a direita da
    /// folha deitada.
    pub fn for_sheet(
        self,
        paper_width: f64,
        paper_height: f64,
        sheet_width: f64,
        sheet_height: f64,
    ) -> Self {
        let turned = (sheet_width > sheet_height) != (paper_width > paper_height)
            && (paper_width - paper_height).abs() > 1.0;
        if turned {
            Self {
                left_points: self.bottom_points,
                top_points: self.left_points,
                right_points: self.top_points,
                bottom_points: self.right_points,
            }
        } else {
            self
        }
    }

    /// Frações (esquerda, topo, direita, embaixo) da folha
    /// desenhada na prévia, para a camada do tracejado por
    /// cima da imagem pronta: clicar no checkbox só redesenha
    /// essa camada, sem renderizar a folha de novo. A folha
    /// composta é o papel em pé ou deitado; a proporção da
    /// imagem diz qual. Folha inteira (sem borda) não tem
    /// camada.
    pub fn overlay_fractions(
        self,
        paper_width: f64,
        paper_height: f64,
        sheet_ratio: f64,
    ) -> Option<(f64, f64, f64, f64)> {
        if self == Self::FULL_SHEET
            || paper_width <= 0.0
            || paper_height <= 0.0
            || !sheet_ratio.is_finite()
            || sheet_ratio <= 0.0
        {
            return None;
        }
        let upright = (paper_width, paper_height);
        let turned = (paper_height, paper_width);
        let (sheet_width, sheet_height) = if (turned.0 / turned.1 - sheet_ratio).abs()
            < (upright.0 / upright.1 - sheet_ratio).abs()
        {
            turned
        } else {
            upright
        };
        let area = self.for_sheet(paper_width, paper_height, sheet_width, sheet_height);
        Some((
            area.left_points / sheet_width,
            area.top_points / sheet_height,
            area.right_points / sheet_width,
            area.bottom_points / sheet_height,
        ))
    }

    fn is_valid_for(self, width: f64, height: f64) -> bool {
        [
            self.left_points,
            self.top_points,
            self.right_points,
            self.bottom_points,
        ]
        .iter()
        .all(|margin| margin.is_finite() && *margin >= 0.0)
            && self.left_points + self.right_points < width
            && self.top_points + self.bottom_points < height
    }
}

/// Um formato anunciado com a área imprimível dele. Largura e
/// altura podem ser faixa (personalizado): a medida escolhida
/// dentro da faixa usa as mesmas margens.
#[derive(Clone, Debug, PartialEq)]
pub struct PrintableMedia {
    pub min_width_points: f64,
    pub max_width_points: f64,
    pub min_height_points: f64,
    pub max_height_points: f64,
    pub area: PrintableArea,
    /// Nome do formato como a fila anunciou, quando anuncia.
    pub media_name: Option<String>,
    pub media_type: Option<String>,
    pub media_source: Option<String>,
    pub duplex_supported: Option<bool>,
}

/// Tipo de papel no nome comum: a fila anuncia "stationery"
/// e a opção escolhida chama o mesmo papel de "Plain" — sem
/// sinônimo, a área certa era descartada. `None` = nome que
/// não conhecemos (não exclui entrada, só pontua menos).
fn canonical_media_type(normalized: &str) -> Option<&'static str> {
    Some(match normalized {
        "plain" | "plainpaper" | "normal" | "standard" | "stationery" => "stationery",
        "glossy" | "glossyphoto" | "photoglossy" | "photographic" | "photographicglossy"
        | "photo" | "photopaper" | "premiumglossy" => "photographic",
        "matte" | "photomatte" | "photographicmatte" => "photographic-matte",
        "transparency" | "transparent" => "transparency",
        "envelope" => "envelope",
        "card" | "cardstock" | "thick" => "cardstock",
        "label" | "labels" => "labels",
        "recycled" | "stationeryrecycled" => "stationery-recycled",
        _ => return None,
    })
}

/// Origem do papel no nome comum ("Tray1" escolhido,
/// "main" anunciado).
fn canonical_media_source(normalized: &str) -> Option<&'static str> {
    Some(match normalized {
        "main" | "tray1" | "cassette" | "cassette1" | "tray" | "upper" => "main",
        "manual" | "manualfeed" | "bypass" | "mptray" | "multipurpose" => "manual",
        "alternate" | "tray2" | "cassette2" | "lower" => "alternate",
        "rear" | "rearfeed" => "rear",
        "front" | "frontfeed" => "front",
        "auto" | "automatic" => "auto",
        _ => return None,
    })
}

fn normalized(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect()
}

/// Área imprimível do papel escolhido nesta fila, casando
/// formato e, quando anunciados, tipo/origem do papel e frente
/// e verso escolhidos. Papel sem borda anunciado é folha até a
/// beirada. Sem anúncio que case, `None` — nunca uma margem
/// chutada.
pub fn printable_area_for(
    areas: &[PrintableMedia],
    paper: &PaperSize,
    selected_options: &[(String, String)],
    duplex: Option<bool>,
) -> Option<PrintableArea> {
    if crate::paper_sizes::is_borderless_paper(paper) {
        return Some(PrintableArea::FULL_SHEET);
    }
    let selected = |wanted: &[&str]| {
        selected_options
            .iter()
            .find(|(name, _)| wanted.contains(&normalized(name).as_str()))
            .map(|(_, value)| normalized(value))
    };
    let media_type = selected(&["mediatype", "papertype", "brmediatype", "cnmediatype"]);
    let media_source = selected(&[
        "inputslot",
        "papersource",
        "mediasource",
        "brinputslot",
        "cninputslot",
    ]);
    // Tolerância de leitura: catálogo e fila arredondam o mesmo
    // formato de jeitos ligeiramente diferentes.
    const TOLERANCE: f64 = 4.0;
    let mut best: Option<(i32, f64, PrintableArea)> = None;
    for entry in areas {
        if paper.width_points < entry.min_width_points - TOLERANCE
            || paper.width_points > entry.max_width_points + TOLERANCE
            || paper.height_points < entry.min_height_points - TOLERANCE
            || paper.height_points > entry.max_height_points + TOLERANCE
        {
            continue;
        }
        if !entry
            .area
            .is_valid_for(paper.width_points, paper.height_points)
        {
            continue;
        }
        // Entrada sem borda não é a área do formato normal:
        // quem escolheu sem borda já saiu acima.
        let borderless_entry = entry
            .media_name
            .as_deref()
            .is_some_and(crate::paper_sizes::is_borderless_media);
        if borderless_entry {
            continue;
        }
        let mut score = 0;
        if let Some(name) = &entry.media_name {
            if normalized(name) == normalized(&paper.media)
                || normalized(name) == normalized(&paper.name)
            {
                score += 8;
            }
        }
        for (announced, chosen, canonical) in [
            (
                &entry.media_type,
                &media_type,
                canonical_media_type as fn(&str) -> Option<&'static str>,
            ),
            (&entry.media_source, &media_source, canonical_media_source),
        ] {
            match (announced, chosen) {
                (Some(announced), Some(chosen)) => {
                    let announced = normalized(announced);
                    match (canonical(&announced), canonical(chosen)) {
                        (Some(a), Some(c)) if a == c => score += 4,
                        (Some(_), Some(_)) => {
                            score = i32::MIN;
                            break;
                        }
                        _ if announced == *chosen => score += 4,
                        // Nome desconhecido de um dos lados:
                        // não descarta a área, só prefere outra
                        // que case pelo nome.
                        _ => score -= 2,
                    }
                }
                (Some(_), None) => score -= 1,
                _ => {}
            }
        }
        if score == i32::MIN {
            continue;
        }
        if let (Some(announced), Some(chosen)) = (entry.duplex_supported, duplex) {
            if announced == chosen {
                score += 2;
            } else {
                continue;
            }
        }
        // Formato normal com margem zero e com margem na mesma
        // fila: a com margem é a do formato normal.
        if entry.area != PrintableArea::FULL_SHEET {
            score += 1;
        }
        let restrictive = entry.area.left_points
            + entry.area.top_points
            + entry.area.right_points
            + entry.area.bottom_points;
        let better = match &best {
            None => true,
            Some((best_score, best_restrictive, _)) => {
                score > *best_score || (score == *best_score && restrictive > *best_restrictive)
            }
        };
        if better {
            best = Some((score, restrictive, entry.area));
        }
    }
    best.map(|(_, _, area)| area)
}

/// Consulta a área imprimível anunciada pela fila. Vazio =
/// a fila não informou (ou não respondeu): nada é inventado.
pub fn query_printable_areas(printer: &str) -> Vec<PrintableMedia> {
    let Some(payload) = query_cups_ipp(printer, &build_area_request(printer)) else {
        return Vec::new();
    };
    parse_printable_areas(&payload).unwrap_or_default()
}

fn build_area_request(printer: &str) -> Vec<u8> {
    // Get-Printer-Attributes (0x000B), só os atributos da área:
    // pedir tudo é pesado e há impressora que não responde.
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
        "media-col-database",
        "media-col-ready",
        "media-col-default",
        "media-top-margin-supported",
        "media-left-margin-supported",
        "media-right-margin-supported",
        "media-bottom-margin-supported",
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

// ---------- Leitura da resposta (coleções) ----------

#[derive(Clone, Debug, PartialEq)]
enum Value {
    Integer(i32),
    Range(i32, i32),
    Text(String),
    Boolean(bool),
    Collection(Vec<(String, Vec<Value>)>),
    Other,
}

impl Value {
    fn integer(&self) -> Option<i32> {
        match self {
            Value::Integer(value) => Some(*value),
            _ => None,
        }
    }

    fn text(&self) -> Option<&str> {
        match self {
            Value::Text(text) if !text.trim().is_empty() => Some(text.trim()),
            _ => None,
        }
    }

    fn collection(&self) -> Option<&[(String, Vec<Value>)]> {
        match self {
            Value::Collection(members) => Some(members),
            _ => None,
        }
    }
}

fn member<'a>(members: &'a [(String, Vec<Value>)], name: &str) -> Option<&'a [Value]> {
    members
        .iter()
        .find(|(member_name, _)| member_name == name)
        .map(|(_, values)| values.as_slice())
}

/// Centésimos de milímetro (unidade da fila) para pontos.
fn hundredths_mm(value: i32) -> f64 {
    f64::from(value) / 100.0 * 72.0 / 25.4
}

fn dimension(values: Option<&[Value]>) -> Option<(f64, f64)> {
    match values?.first()? {
        Value::Integer(value) if *value > 0 => {
            let points = hundredths_mm(*value);
            Some((points, points))
        }
        Value::Range(low, high) if *low > 0 && high >= low => {
            Some((hundredths_mm(*low), hundredths_mm(*high)))
        }
        _ => None,
    }
}

fn margin(values: Option<&[Value]>) -> Option<f64> {
    let value = values?.first()?.integer()?;
    (value >= 0).then(|| hundredths_mm(value))
}

fn entry_from_collection(members: &[(String, Vec<Value>)]) -> Option<PrintableMedia> {
    let size = member(members, "media-size")?.first()?.collection()?;
    let (min_width, max_width) = dimension(member(size, "x-dimension"))?;
    let (min_height, max_height) = dimension(member(size, "y-dimension"))?;
    // As quatro margens, ou nenhuma: margem que falta não se
    // completa com chute.
    let area = PrintableArea {
        left_points: margin(member(members, "media-left-margin"))?,
        top_points: margin(member(members, "media-top-margin"))?,
        right_points: margin(member(members, "media-right-margin"))?,
        bottom_points: margin(member(members, "media-bottom-margin"))?,
    };
    let text_member = |name: &str| {
        member(members, name)
            .and_then(|values| values.first())
            .and_then(Value::text)
            .map(str::to_string)
    };
    Some(PrintableMedia {
        min_width_points: min_width,
        max_width_points: max_width,
        min_height_points: min_height,
        max_height_points: max_height,
        area,
        media_name: text_member("media-size-name")
            .or_else(|| text_member("media-key"))
            .or_else(|| text_member("media-name")),
        media_type: text_member("media-type"),
        media_source: text_member("media-source"),
        duplex_supported: member(members, "duplex-supported")
            .and_then(|values| values.first())
            .and_then(|value| match value {
                Value::Boolean(flag) => Some(*flag),
                _ => None,
            }),
    })
}

/// Lê os formatos com área da resposta. `None` = resposta
/// ilegível ou de erro; lista vazia = fila sem anúncio de área.
pub fn parse_printable_areas(payload: &[u8]) -> Option<Vec<PrintableMedia>> {
    let attributes = parse_ipp_attributes(payload)?;
    let mut areas: Vec<PrintableMedia> = Vec::new();
    for name in ["media-col-database", "media-col-ready", "media-col-default"] {
        let Some(values) = attributes
            .iter()
            .find(|(attr_name, _)| attr_name == name)
            .map(|(_, values)| values)
        else {
            continue;
        };
        for value in values {
            if let Some(entry) = value.collection().and_then(entry_from_collection) {
                if !areas.contains(&entry) {
                    areas.push(entry);
                }
            }
        }
    }
    if areas.is_empty() {
        // Reserva honesta: um único valor suportado de cada
        // margem é a margem da fila; vários valores são opções
        // de pedido, não a área de cada formato.
        let single = |name: &str| {
            let values = attributes
                .iter()
                .find(|(attr_name, _)| attr_name == name)
                .map(|(_, values)| values)?;
            let mut margins: Vec<i32> = values.iter().filter_map(Value::integer).collect();
            margins.sort_unstable();
            margins.dedup();
            match margins.as_slice() {
                [only] if *only >= 0 => Some(hundredths_mm(*only)),
                _ => None,
            }
        };
        if let (Some(left), Some(top), Some(right), Some(bottom)) = (
            single("media-left-margin-supported"),
            single("media-top-margin-supported"),
            single("media-right-margin-supported"),
            single("media-bottom-margin-supported"),
        ) {
            areas.push(PrintableMedia {
                min_width_points: 0.0,
                max_width_points: f64::INFINITY,
                min_height_points: 0.0,
                max_height_points: f64::INFINITY,
                area: PrintableArea {
                    left_points: left,
                    top_points: top,
                    right_points: right,
                    bottom_points: bottom,
                },
                media_name: None,
                media_type: None,
                media_source: None,
                duplex_supported: None,
            });
        }
    }
    Some(areas)
}

struct Token {
    tag: u8,
    name: String,
    value: Vec<u8>,
}

fn tokens(payload: &[u8]) -> Option<Vec<Token>> {
    if payload.len() < 8 {
        return None;
    }
    let status = u16::from_be_bytes([payload[2], payload[3]]);
    if status >= 0x0100 {
        return None;
    }
    let mut out = Vec::new();
    let mut index = 8usize;
    while index < payload.len() {
        let tag = payload[index];
        index += 1;
        if tag == 3 {
            break;
        }
        if tag < 0x10 {
            out.push(Token {
                tag,
                name: String::new(),
                value: Vec::new(),
            });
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
        let value = payload[index..index + value_len].to_vec();
        index += value_len;
        out.push(Token { tag, name, value });
    }
    Some(out)
}

fn scalar(token: &Token) -> Value {
    match token.tag {
        0x21 | 0x23 => token
            .value
            .as_slice()
            .try_into()
            .map(|bytes| Value::Integer(i32::from_be_bytes(bytes)))
            .unwrap_or(Value::Other),
        0x22 => token
            .value
            .first()
            .map(|byte| Value::Boolean(*byte != 0))
            .unwrap_or(Value::Other),
        0x33 if token.value.len() == 8 => Value::Range(
            i32::from_be_bytes(token.value[0..4].try_into().unwrap()),
            i32::from_be_bytes(token.value[4..8].try_into().unwrap()),
        ),
        0x41..=0x49 => Value::Text(String::from_utf8_lossy(&token.value).into_owned()),
        _ => Value::Other,
    }
}

/// Um valor a partir do token atual (coleção consome até o
/// fim dela); devolve o valor e o próximo índice.
fn parse_value(tokens: &[Token], index: usize) -> Option<(Value, usize)> {
    let token = tokens.get(index)?;
    if token.tag != 0x34 {
        return Some((scalar(token), index + 1));
    }
    let mut members: Vec<(String, Vec<Value>)> = Vec::new();
    let mut index = index + 1;
    loop {
        let token = tokens.get(index)?;
        if token.tag == 0x37 {
            return Some((Value::Collection(members), index + 1));
        }
        // Nome do membro, depois o valor (ou valores) dele.
        if token.tag != 0x4A {
            return None;
        }
        let member_name = String::from_utf8_lossy(&token.value).into_owned();
        index += 1;
        let mut values = Vec::new();
        let (value, next) = parse_value(tokens, index)?;
        values.push(value);
        index = next;
        while let Some(extra) = tokens.get(index) {
            if !extra.name.is_empty() || matches!(extra.tag, 0x37 | 0x4A) || extra.tag < 0x10 {
                break;
            }
            let (value, next) = parse_value(tokens, index)?;
            values.push(value);
            index = next;
        }
        members.push((member_name, values));
    }
}

fn parse_ipp_attributes(payload: &[u8]) -> Option<Vec<(String, Vec<Value>)>> {
    let tokens = tokens(payload)?;
    let mut attributes: Vec<(String, Vec<Value>)> = Vec::new();
    let mut index = 0usize;
    while index < tokens.len() {
        let token = &tokens[index];
        if token.tag < 0x10 {
            index += 1;
            continue;
        }
        if token.name.is_empty() {
            // Valor a mais do atributo anterior.
            let (value, next) = parse_value(&tokens, index)?;
            attributes.last_mut()?.1.push(value);
            index = next;
            continue;
        }
        let name = token.name.clone();
        let (value, next) = parse_value(&tokens, index)?;
        index = next;
        match attributes
            .iter_mut()
            .find(|(attr_name, _)| *attr_name == name)
        {
            Some((_, values)) => values.push(value),
            None => attributes.push((name, vec![value])),
        }
    }
    Some(attributes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::printing::{PAPER_A4, PAPER_LETTER};

    fn attr(out: &mut Vec<u8>, tag: u8, name: &str, value: &[u8]) {
        out.push(tag);
        out.extend_from_slice(&(name.len() as u16).to_be_bytes());
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(&(value.len() as u16).to_be_bytes());
        out.extend_from_slice(value);
    }

    fn member(out: &mut Vec<u8>, name: &str) {
        attr(out, 0x4A, "", name.as_bytes());
    }

    fn integer(out: &mut Vec<u8>, name: &str, value: i32) {
        attr(out, 0x21, name, &value.to_be_bytes());
    }

    /// Entrada da base: formato em centésimos de mm e margens
    /// esquerda/topo/direita/base, também em centésimos.
    fn media_entry(
        out: &mut Vec<u8>,
        first: bool,
        width: i32,
        height: i32,
        margins: (i32, i32, i32, i32),
        media_type: Option<&str>,
    ) {
        attr(
            out,
            0x34,
            if first { "media-col-database" } else { "" },
            &[],
        );
        member(out, "media-size");
        attr(out, 0x34, "", &[]);
        member(out, "x-dimension");
        integer(out, "", width);
        member(out, "y-dimension");
        integer(out, "", height);
        attr(out, 0x37, "", &[]);
        member(out, "media-left-margin");
        integer(out, "", margins.0);
        member(out, "media-top-margin");
        integer(out, "", margins.1);
        member(out, "media-right-margin");
        integer(out, "", margins.2);
        member(out, "media-bottom-margin");
        integer(out, "", margins.3);
        if let Some(media_type) = media_type {
            member(out, "media-type");
            attr(out, 0x44, "", media_type.as_bytes());
        }
        attr(out, 0x37, "", &[]);
    }

    fn response() -> Vec<u8> {
        // A4 comum (3/3/3/5 mm), A4 fotográfico (0 em tudo) e
        // Carta (6,35 mm em tudo), como uma fila anuncia.
        let mut out = vec![1, 1, 0, 0, 0, 0, 0, 1, 4];
        media_entry(
            &mut out,
            true,
            21000,
            29700,
            (300, 300, 300, 500),
            Some("stationery"),
        );
        media_entry(
            &mut out,
            false,
            21000,
            29700,
            (0, 0, 0, 0),
            Some("photographic"),
        );
        media_entry(&mut out, false, 21590, 27940, (635, 635, 635, 635), None);
        out.push(3);
        out
    }

    #[test]
    fn announced_area_varies_by_printer_paper_and_type() {
        let areas = parse_printable_areas(&response()).expect("areas");
        assert_eq!(areas.len(), 3);
        // "Plain" escolhido casa com "stationery" anunciado:
        // é o mesmo papel com outro nome.
        let plain = [("MediaType".to_string(), "Plain".to_string())];
        let a4 = printable_area_for(&areas, &PAPER_A4, &plain, None).expect("a4 area");
        assert!((a4.left_points - 3.0 * 72.0 / 25.4).abs() < 0.01);
        assert!((a4.bottom_points - 5.0 * 72.0 / 25.4).abs() < 0.01);
        // Tipo fotográfico da mesma fila: área até a beirada.
        let photo = [("MediaType".to_string(), "Glossy".to_string())];
        assert_eq!(
            printable_area_for(&areas, &PAPER_A4, &photo, None),
            Some(PrintableArea::FULL_SHEET)
        );
        // Carta, outra margem; formato sem anúncio, nenhuma.
        let letter = printable_area_for(&areas, &PAPER_LETTER, &[], None).expect("letter");
        assert!((letter.top_points - 6.35 * 72.0 / 25.4).abs() < 0.01);
        let a3 = crate::printing::paper_size_by_name("A3");
        assert_eq!(printable_area_for(&areas, &a3, &[], None), None);
        // Sem borda anunciado é folha inteira, mesmo sem base.
        let borderless = crate::printing::paper_size_by_name("A4.Borderless");
        assert_eq!(
            printable_area_for(&[], &borderless, &[], None),
            Some(PrintableArea::FULL_SHEET)
        );
    }

    #[test]
    fn single_supported_margins_are_the_fallback() {
        let mut out = vec![1, 1, 0, 0, 0, 0, 0, 1, 4];
        for name in [
            "media-left-margin-supported",
            "media-top-margin-supported",
            "media-right-margin-supported",
            "media-bottom-margin-supported",
        ] {
            integer(&mut out, name, 500);
        }
        out.push(3);
        let areas = parse_printable_areas(&out).expect("fallback");
        let area = printable_area_for(&areas, &PAPER_A4, &[], None).expect("area");
        assert!((area.left_points - 5.0 * 72.0 / 25.4).abs() < 0.01);
        // Vários valores suportados não são a área de ninguém.
        let mut many = vec![1, 1, 0, 0, 0, 0, 0, 1, 4];
        for name in [
            "media-left-margin-supported",
            "media-top-margin-supported",
            "media-right-margin-supported",
            "media-bottom-margin-supported",
        ] {
            integer(&mut many, name, 0);
            integer(&mut many, "", 500);
        }
        many.push(3);
        assert!(parse_printable_areas(&many).expect("many").is_empty());
        assert!(parse_printable_areas(&[1, 1, 4, 0, 0, 0, 0, 1, 3]).is_none());
    }

    #[test]
    fn sheet_turned_rotates_the_margins() {
        let area = PrintableArea {
            left_points: 1.0,
            top_points: 2.0,
            right_points: 3.0,
            bottom_points: 4.0,
        };
        assert_eq!(area.for_sheet(595.0, 842.0, 595.0, 842.0), area);
        let turned = area.for_sheet(595.0, 842.0, 842.0, 595.0);
        assert_eq!(
            (
                turned.left_points,
                turned.top_points,
                turned.right_points,
                turned.bottom_points
            ),
            (4.0, 1.0, 2.0, 3.0)
        );
    }

    #[test]
    fn overlay_fractions_follow_the_sheet_orientation() {
        let area = PrintableArea {
            left_points: 28.35,
            top_points: 42.52,
            right_points: 56.69,
            bottom_points: 70.87,
        };
        let (left, top, right, bottom) = area
            .overlay_fractions(595.0, 842.0, 595.0 / 842.0)
            .expect("upright");
        assert!((left - 28.35 / 595.0).abs() < 1e-9);
        assert!((top - 42.52 / 842.0).abs() < 1e-9);
        assert!((right - 56.69 / 595.0).abs() < 1e-9);
        assert!((bottom - 70.87 / 842.0).abs() < 1e-9);
        // Folha deitada: margens giram junto.
        let (left, top, right, bottom) = area
            .overlay_fractions(595.0, 842.0, 842.0 / 595.0)
            .expect("turned");
        assert!((left - 70.87 / 842.0).abs() < 1e-9);
        assert!((top - 28.35 / 595.0).abs() < 1e-9);
        assert!((right - 42.52 / 842.0).abs() < 1e-9);
        assert!((bottom - 56.69 / 595.0).abs() < 1e-9);
        assert_eq!(
            PrintableArea::FULL_SHEET.overlay_fractions(595.0, 842.0, 0.7),
            None
        );
    }

    #[test]
    fn request_asks_only_the_area_attributes() {
        let request = build_area_request("Canon G4010");
        assert_eq!(&request[2..4], &[0, 11]);
        let text = String::from_utf8_lossy(&request);
        assert!(text.contains("media-col-database"));
        assert!(text.contains("ipp://localhost/printers/Canon%20G4010"));
    }
}
