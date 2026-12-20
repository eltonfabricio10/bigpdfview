//! Internacionalização no formato gettext: o original no código é
//! inglês, as traduções vivem em `po/<idioma>.po` e são embutidas no
//! binário pelo `build.rs`. Se houver um `.mo` instalado em
//! `/usr/share/locale/<idioma>/LC_MESSAGES/bigpdfview.mo` (ou no
//! diretório de `BIGPDFVIEW_LOCALE_DIR`), ele tem preferência, para a
//! comunidade atualizar tradução sem recompilar o programa.

use std::collections::HashMap;
use std::sync::OnceLock;

include!(concat!(env!("OUT_DIR"), "/catalogs.rs"));

struct Catalog {
    lang: &'static str,
    entries: HashMap<String, String>,
}

static CATALOG: OnceLock<Option<Catalog>> = OnceLock::new();

/// Idiomas com tradução embutida, na ordem de `po/LINGUAS`.
pub(crate) fn available_languages() -> Vec<&'static str> {
    EMBEDDED.iter().map(|(lang, _)| *lang).collect()
}

fn catalog() -> Option<&'static Catalog> {
    CATALOG
        .get_or_init(|| {
            let wanted = wanted_locales();
            let lang = pick_language(&wanted)?;
            let entries = load_external_mo(lang).unwrap_or_else(|| {
                EMBEDDED
                    .iter()
                    .find(|(name, _)| *name == lang)
                    .map(|(_, pairs)| {
                        pairs
                            .iter()
                            .map(|(id, text)| (id.to_string(), text.to_string()))
                            .collect()
                    })
                    .unwrap_or_default()
            });
            Some(Catalog { lang, entries })
        })
        .as_ref()
}

/// Locale pedido pelo ambiente, na ordem do gettext:
/// LANGUAGE (lista), LC_ALL, LC_MESSAGES, LANG.
fn wanted_locales() -> Vec<String> {
    for var in ["LANGUAGE", "LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Ok(value) = std::env::var(var) {
            let list: Vec<String> = value
                .split(':')
                .map(|part| part.trim().to_string())
                .filter(|part| !part.is_empty())
                .collect();
            if !list.is_empty() {
                return list;
            }
        }
    }
    Vec::new()
}

/// Casa o locale pedido com um idioma embutido: exato, depois só o
/// idioma (es_ES -> es), com pt sem região caindo em pt_BR.
fn pick_language(wanted: &[String]) -> Option<&'static str> {
    let available = available_languages();
    for raw in wanted {
        let locale = raw
            .split(['.', '@'])
            .next()
            .unwrap_or(raw)
            .replace('-', "_");
        if locale == "C" || locale == "POSIX" || locale.starts_with("en") {
            return None;
        }
        if let Some(found) = available.iter().find(|lang| **lang == locale) {
            return Some(found);
        }
        let base = locale.split('_').next().unwrap_or(&locale);
        if base == "pt" {
            if let Some(found) = available.iter().find(|lang| **lang == "pt_BR") {
                return Some(found);
            }
        }
        if let Some(found) = available
            .iter()
            .find(|lang| lang.split('_').next() == Some(base))
        {
            return Some(found);
        }
    }
    None
}

fn load_external_mo(lang: &str) -> Option<HashMap<String, String>> {
    let mut dirs = Vec::new();
    if let Ok(dir) = std::env::var("BIGPDFVIEW_LOCALE_DIR") {
        dirs.push(dir);
    }
    dirs.push("/usr/share/locale".to_string());
    for dir in dirs {
        let path = format!("{dir}/{lang}/LC_MESSAGES/bigpdfview.mo");
        if let Ok(bytes) = std::fs::read(&path) {
            if let Some(entries) = parse_mo(&bytes) {
                if !entries.is_empty() {
                    return Some(entries);
                }
            }
        }
    }
    None
}

/// Leitor mínimo do formato .mo do gettext (little/big endian).
fn parse_mo(bytes: &[u8]) -> Option<HashMap<String, String>> {
    if bytes.len() < 28 {
        return None;
    }
    let word = |offset: usize, big: bool| -> Option<u32> {
        let raw: [u8; 4] = bytes.get(offset..offset + 4)?.try_into().ok()?;
        Some(if big {
            u32::from_be_bytes(raw)
        } else {
            u32::from_le_bytes(raw)
        })
    };
    let big = match word(0, false)? {
        0x9504_12de => false,
        0xde12_0495 => true,
        _ => return None,
    };
    let count = word(8, big)? as usize;
    let ids_at = word(12, big)? as usize;
    let texts_at = word(16, big)? as usize;
    let read = |table: usize, index: usize| -> Option<String> {
        let len = word(table + index * 8, big)? as usize;
        let at = word(table + index * 8 + 4, big)? as usize;
        String::from_utf8(bytes.get(at..at + len)?.to_vec()).ok()
    };
    let mut entries = HashMap::new();
    for index in 0..count {
        let id = read(ids_at, index)?;
        let text = read(texts_at, index)?;
        // No .mo do gettext a chave plural é "singular\0plural";
        // o catálogo embutido e a busca do ntr usam só o singular
        // (as formas vêm juntas no valor, separadas por '\0').
        // Sem normalizar aqui, toda string plural do programa
        // instalado caía para o inglês.
        let id = id.split('\0').next().unwrap_or(&id).to_string();
        if !id.is_empty() && !text.is_empty() {
            entries.insert(id, text);
        }
    }
    Some(entries)
}

/// Idioma ativo da interface ("en" quando é o original).
pub(crate) fn current_language() -> &'static str {
    catalog().map(|cat| cat.lang).unwrap_or("en")
}

/// Traduz uma string original em inglês para o idioma do usuário.
pub(crate) fn tr(msgid: &str) -> String {
    match catalog() {
        Some(cat) => cat
            .entries
            .get(msgid)
            .cloned()
            .unwrap_or_else(|| msgid.to_string()),
        None => msgid.to_string(),
    }
}

/// Traduz e preenche marcadores `{nome}` com os valores dados.
pub(crate) fn trf(msgid: &str, args: &[(&str, String)]) -> String {
    fill(&tr(msgid), args)
}

fn fill(template: &str, args: &[(&str, String)]) -> String {
    let mut out = template.to_string();
    for (name, value) in args {
        out = out.replace(&format!("{{{name}}}"), value);
    }
    out
}

/// Forma plural conforme a regra do idioma ativo; `args` deve
/// conter o marcador `{count}` quando o texto o usa.
pub(crate) fn ntr(singular: &str, plural: &str, count: u64, args: &[(&str, String)]) -> String {
    let lang = catalog().map(|cat| cat.lang).unwrap_or("en");
    let form = plural_index(lang, count);
    let template = match catalog() {
        Some(cat) => cat
            .entries
            .get(singular)
            .and_then(|joined| joined.split('\0').nth(form))
            .map(|text| text.to_string())
            .unwrap_or_else(|| {
                if form == 0 {
                    singular.to_string()
                } else {
                    plural.to_string()
                }
            }),
        None => {
            if form == 0 {
                singular.to_string()
            } else {
                plural.to_string()
            }
        }
    };
    fill(&template, args)
}

/// Índice da forma plural nas regras dos idiomas embutidos.
fn plural_index(lang: &str, n: u64) -> usize {
    match lang {
        // Sem distinção de plural.
        "ja" | "zh_CN" => 0,
        // Russo: 1, 2-4, resto (com as exceções dos 11-14).
        "ru" => {
            let mod10 = n % 10;
            let mod100 = n % 100;
            if mod10 == 1 && mod100 != 11 {
                0
            } else if (2..=4).contains(&mod10) && !(12..=14).contains(&mod100) {
                1
            } else {
                2
            }
        }
        // Francês e português: 0 e 1 no singular.
        "fr" | "pt_BR" | "pt_PT" => usize::from(n > 1),
        // Inglês, espanhol, alemão, italiano: só 1 no singular.
        _ => usize::from(n != 1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locale_matching() {
        assert_eq!(pick_language(&["pt_BR.UTF-8".into()]), Some("pt_BR"));
        assert_eq!(pick_language(&["pt_PT".into()]), Some("pt_PT"));
        assert_eq!(pick_language(&["es_ES.UTF-8".into()]), Some("es"));
        assert_eq!(pick_language(&["de_DE@euro".into()]), Some("de"));
        assert_eq!(pick_language(&["en_US.UTF-8".into()]), None);
        assert_eq!(pick_language(&["C".into()]), None);
        assert_eq!(pick_language(&["xx_YY".into()]), None);
    }

    #[test]
    fn plural_rules() {
        assert_eq!(plural_index("en", 1), 0);
        assert_eq!(plural_index("en", 0), 1);
        assert_eq!(plural_index("fr", 0), 0);
        assert_eq!(plural_index("pt_BR", 1), 0);
        assert_eq!(plural_index("ru", 1), 0);
        assert_eq!(plural_index("ru", 3), 1);
        assert_eq!(plural_index("ru", 5), 2);
        assert_eq!(plural_index("ru", 21), 0);
        assert_eq!(plural_index("ja", 5), 0);
        assert_eq!(plural_index("zh_CN", 0), 0);
    }

    #[test]
    fn fill_placeholders() {
        let args = [("page", "3".to_string()), ("total", "10".to_string())];
        assert_eq!(fill("Page {page} of {total}", &args), "Page 3 of 10");
    }

    /// Monta um .mo mínimo (little endian) com as entradas dadas,
    /// no mesmo formato que o gettext e o compile-translations.py
    /// geram: chave plural é "singular\0plural".
    fn build_mo(entries: &[(&str, &str)]) -> Vec<u8> {
        let header_size = 28usize;
        let table_size = entries.len() * 8;
        let ids_start = header_size + table_size * 2;
        let mut ids = Vec::new();
        let mut id_offsets = Vec::new();
        for (id, _) in entries {
            id_offsets.push((id.len(), ids_start + ids.len()));
            ids.extend_from_slice(id.as_bytes());
            ids.push(0);
        }
        let texts_start = ids_start + ids.len();
        let mut texts = Vec::new();
        let mut text_offsets = Vec::new();
        for (_, text) in entries {
            text_offsets.push((text.len(), texts_start + texts.len()));
            texts.extend_from_slice(text.as_bytes());
            texts.push(0);
        }
        let mut out = Vec::new();
        for word in [
            0x9504_12deu32,
            0,
            entries.len() as u32,
            header_size as u32,
            (header_size + table_size) as u32,
            0,
            0,
        ] {
            out.extend_from_slice(&word.to_le_bytes());
        }
        for (len, offset) in id_offsets.iter().chain(&text_offsets) {
            out.extend_from_slice(&(*len as u32).to_le_bytes());
            out.extend_from_slice(&(*offset as u32).to_le_bytes());
        }
        out.extend_from_slice(&ids);
        out.extend_from_slice(&texts);
        out
    }

    #[test]
    fn external_mo_plural_entries_are_found_by_singular() {
        // O pacote instala o .mo em /usr/share/locale e ele tem
        // preferência sobre o catálogo embutido: a chave plural do
        // gettext ("singular\0plural") tem de ser encontrada pela
        // busca do ntr, que procura só pelo singular — senão toda
        // string plural cai para o inglês no programa instalado.
        let singular = "Save a range of pages as a new PDF (document with {count} page). The original is not changed.";
        let plural = "Save a range of pages as a new PDF (document with {count} pages). The original is not changed.";
        let joined_key = format!("{singular}\0{plural}");
        let mo = build_mo(&[
            ("", "Content-Type: text/plain; charset=UTF-8\n"),
            (&joined_key, "forma um\0forma muitos"),
            ("Extract pages", "Extrair páginas"),
        ]);
        let entries = parse_mo(&mo).expect("mo válido");
        assert_eq!(
            entries.get(singular).map(String::as_str),
            Some("forma um\0forma muitos")
        );
        assert_eq!(
            entries.get("Extract pages").map(String::as_str),
            Some("Extrair páginas")
        );
    }

    #[test]
    fn embedded_catalogs_are_complete() {
        // Todos os idiomas embutidos têm exatamente as mesmas chaves.
        let mut reference: Option<Vec<&str>> = None;
        for (lang, pairs) in EMBEDDED {
            let mut keys: Vec<&str> = pairs.iter().map(|(id, _)| *id).collect();
            keys.sort_unstable();
            assert!(
                pairs.iter().all(|(_, text)| !text.is_empty()),
                "{lang} tem tradução vazia"
            );
            match &reference {
                None => reference = Some(keys),
                Some(expected) => assert_eq!(&keys, expected, "{lang} diverge das chaves"),
            }
        }
    }
}
