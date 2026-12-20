//! Idioma do OCR: catálogo conhecido, resolução da preferência
//! ("auto" segue a interface) contra os idiomas realmente
//! instalados no Tesseract e mensagens claras quando falta o
//! pacote. Combinações com inglês ("por+eng") ajudam em
//! documento que mistura os dois.

use crate::i18n::{tr, trf};

/// Idiomas principais: código do Tesseract na ordem em que
/// aparecem nas Preferências.
pub const MAIN_LANGUAGES: [&str; 9] = [
    "por", "eng", "spa", "fra", "deu", "ita", "rus", "chi_sim", "jpn",
];

/// Código do Tesseract para o idioma da interface.
pub fn code_for_ui_language(lang: &str) -> &'static str {
    match lang {
        "pt_BR" | "pt_PT" => "por",
        "es" => "spa",
        "fr" => "fra",
        "de" => "deu",
        "it" => "ita",
        "ru" => "rus",
        "zh_CN" => "chi_sim",
        "ja" => "jpn",
        _ => "eng",
    }
}

/// Código do idioma da interface atual.
pub fn interface_code() -> &'static str {
    code_for_ui_language(crate::i18n::current_language())
}

/// Nome legível no idioma da interface; código desconhecido
/// aparece como ele mesmo, nunca some.
pub fn display_name(code: &str) -> String {
    code.split('+')
        .map(|part| match part {
            "por" => tr("Portuguese"),
            "eng" => tr("English"),
            "spa" => tr("Spanish"),
            "fra" => tr("French"),
            "deu" => tr("German"),
            "ita" => tr("Italian"),
            "rus" => tr("Russian"),
            "chi_sim" => tr("Chinese (Simplified)"),
            "jpn" => tr("Japanese"),
            other => other.to_string(),
        })
        .collect::<Vec<_>>()
        .join(" + ")
}

/// Pacote do idioma no Arch (AUR/pacman).
pub fn arch_package(code: &str) -> String {
    format!("tesseract-data-{code}")
}

/// Pacote do idioma no Ubuntu/Debian.
pub fn apt_package(code: &str) -> String {
    // No apt, chinês simplificado usa hífen no lugar do sublinhado.
    format!("tesseract-ocr-{}", code.replace('_', "-"))
}

/// Preferência válida: "auto" ou códigos separados por "+".
/// Qualquer outra coisa volta para "auto".
pub fn normalize(value: &str) -> String {
    let value = value.trim().to_ascii_lowercase();
    if value == "auto" || value.is_empty() {
        return "auto".to_string();
    }
    let valid = value.split('+').all(|part| {
        !part.is_empty()
            && part.len() <= 12
            && part.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            && part != "osd"
    });
    if valid {
        value
    } else {
        "auto".to_string()
    }
}

/// Idiomas de verdade instalados (osd é orientação, não idioma),
/// principais primeiro e o resto em ordem alfabética.
pub fn real_languages(installed: &[String]) -> Vec<String> {
    let mut rest: Vec<String> = installed
        .iter()
        .filter(|lang| lang.as_str() != "osd")
        .cloned()
        .collect();
    rest.sort();
    rest.dedup();
    let mut ordered: Vec<String> = MAIN_LANGUAGES
        .iter()
        .filter(|main| rest.iter().any(|lang| lang == *main))
        .map(|main| main.to_string())
        .collect();
    ordered.extend(
        rest.into_iter()
            .filter(|lang| !MAIN_LANGUAGES.contains(&lang.as_str())),
    );
    ordered
}

#[derive(Clone, Debug, PartialEq)]
pub struct Resolved {
    /// Valor para o `-l` do Tesseract (pode ser "por+eng").
    pub code: String,
    /// No automático, o idioma da interface que faltava e fez o
    /// OCR cair para outro — para avisar, nunca calar.
    pub missing_interface: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ResolveError {
    /// Tesseract sem idioma nenhum instalado.
    NoLanguages,
    /// Idioma escolhido (ou parte da combinação) não instalado.
    Missing(Vec<String>),
}

impl ResolveError {
    pub fn message(&self) -> String {
        match self {
            ResolveError::NoLanguages => tr(
                "Tesseract is installed, but with no recognition language. Install a language package (for example tesseract-data-por on Arch, or tesseract-ocr-por on Ubuntu/Debian), then try again.",
            ),
            ResolveError::Missing(codes) => codes
                .iter()
                .map(|code| {
                    trf(
                        "The OCR language package for {language} is not installed. On Arch, install {arch_package}; on Ubuntu/Debian, install {apt_package}. Then try again, or choose another language in Preferences.",
                        &[
                            ("language", display_name(code)),
                            ("arch_package", arch_package(code)),
                            ("apt_package", apt_package(code)),
                        ],
                    )
                })
                .collect::<Vec<_>>()
                .join(" "),
        }
    }
}

/// Resolve a preferência contra o que está instalado. Escolha
/// explícita sem pacote é erro claro; automático sem o idioma da
/// interface cai para inglês (ou o primeiro) avisando qual faltou.
pub fn resolve(
    preference: &str,
    installed: &[String],
    interface: &str,
) -> Result<Resolved, ResolveError> {
    let real = real_languages(installed);
    if real.is_empty() {
        return Err(ResolveError::NoLanguages);
    }
    let preference = normalize(preference);
    if preference != "auto" {
        let missing: Vec<String> = preference
            .split('+')
            .filter(|part| !real.iter().any(|lang| lang == part))
            .map(str::to_string)
            .collect();
        if !missing.is_empty() {
            return Err(ResolveError::Missing(missing));
        }
        return Ok(Resolved {
            code: preference,
            missing_interface: None,
        });
    }
    if real.iter().any(|lang| lang == interface) {
        return Ok(Resolved {
            code: interface.to_string(),
            missing_interface: None,
        });
    }
    let fallback = if real.iter().any(|lang| lang == "eng") {
        "eng".to_string()
    } else {
        real[0].clone()
    };
    Ok(Resolved {
        code: fallback,
        missing_interface: Some(interface.to_string()),
    })
}

/// Opções das Preferências: automático, idiomas instalados,
/// combinações com inglês e — para não perder a escolha nem
/// esconder o problema — o idioma da interface e a escolha salva
/// mesmo quando o pacote não está instalado.
pub fn options(installed: &[String], saved: &str, interface: &str) -> Vec<(String, String)> {
    let real = real_languages(installed);
    let mut list: Vec<(String, String)> =
        vec![("auto".to_string(), tr("Automatic (interface language)"))];
    let mut singles: Vec<String> = real.clone();
    for extra in [interface, saved] {
        for part in extra.split('+') {
            if part != "auto" && !part.is_empty() && !singles.iter().any(|lang| lang == part) {
                singles.push(part.to_string());
            }
        }
    }
    // Principais primeiro também entre os que faltam.
    singles.sort_by_key(|lang| {
        MAIN_LANGUAGES
            .iter()
            .position(|main| main == lang)
            .unwrap_or(usize::MAX)
    });
    for code in &singles {
        let label = if real.contains(code) {
            display_name(code)
        } else {
            trf(
                "{language} (not installed)",
                &[("language", display_name(code))],
            )
        };
        list.push((code.clone(), label));
    }
    if real.iter().any(|lang| lang == "eng") {
        for code in real.iter().filter(|lang| lang.as_str() != "eng") {
            list.push((
                format!("{code}+eng"),
                trf("{language} + English", &[("language", display_name(code))]),
            ));
        }
    }
    // Combinação salva sem inglês instalado continua visível.
    let saved = normalize(saved);
    if saved.contains('+') && !list.iter().any(|(value, _)| value == &saved) {
        list.push((
            saved.clone(),
            trf(
                "{language} (not installed)",
                &[("language", display_name(&saved))],
            ),
        ));
    }
    list
}

/// Aviso sob a escolha nas Preferências, quando há o que avisar.
pub fn note_text(
    preference: &str,
    installed: &[String],
    tesseract_present: bool,
    interface: &str,
) -> Option<String> {
    if !tesseract_present {
        return Some(tr(
            "Tesseract is not installed on this computer, so OCR is unavailable. Install tesseract and a language package (for example tesseract-data-por on Arch, or tesseract-ocr-por on Ubuntu/Debian), then reopen Preferences.",
        ));
    }
    match resolve(preference, installed, interface) {
        Err(error) => Some(error.message()),
        Ok(resolved) => resolved.missing_interface.map(|missing| {
            trf(
                "The {language} package is not installed, so OCR will use {fallback} for now. On Arch, install {arch_package}; on Ubuntu/Debian, install {apt_package}.",
                &[
                    ("language", display_name(&missing)),
                    ("fallback", display_name(&resolved.code)),
                    ("arch_package", arch_package(&missing)),
                    ("apt_package", apt_package(&missing)),
                ],
            )
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn langs(codes: &[&str]) -> Vec<String> {
        codes.iter().map(|code| code.to_string()).collect()
    }

    #[test]
    fn ui_language_maps_to_tesseract_code() {
        assert_eq!(code_for_ui_language("pt_BR"), "por");
        assert_eq!(code_for_ui_language("pt_PT"), "por");
        assert_eq!(code_for_ui_language("es"), "spa");
        assert_eq!(code_for_ui_language("zh_CN"), "chi_sim");
        assert_eq!(code_for_ui_language("en"), "eng");
        assert_eq!(code_for_ui_language("xx"), "eng");
    }

    #[test]
    fn normalize_accepts_auto_and_combinations_only() {
        assert_eq!(normalize("auto"), "auto");
        assert_eq!(normalize(" POR+ENG "), "por+eng");
        assert_eq!(normalize("chi_sim"), "chi_sim");
        assert_eq!(normalize("por; rm -rf"), "auto");
        assert_eq!(normalize("osd"), "auto");
        assert_eq!(normalize(""), "auto");
    }

    #[test]
    fn auto_follows_interface_language() {
        let installed = langs(&["eng", "osd", "por", "spa"]);
        let resolved = resolve("auto", &installed, "por").unwrap();
        assert_eq!(resolved.code, "por");
        assert_eq!(resolved.missing_interface, None);
        let resolved = resolve("auto", &installed, "spa").unwrap();
        assert_eq!(resolved.code, "spa");
    }

    #[test]
    fn auto_without_interface_package_falls_back_and_warns() {
        let installed = langs(&["eng", "osd"]);
        let resolved = resolve("auto", &installed, "por").unwrap();
        assert_eq!(resolved.code, "eng");
        assert_eq!(resolved.missing_interface.as_deref(), Some("por"));
        // Sem inglês, cai para o primeiro de verdade.
        let installed = langs(&["spa", "osd"]);
        let resolved = resolve("auto", &installed, "por").unwrap();
        assert_eq!(resolved.code, "spa");
        assert!(note_text("auto", &installed, true, "por")
            .unwrap()
            .contains("tesseract-data-por"));
    }

    #[test]
    fn explicit_choice_and_combination() {
        let installed = langs(&["eng", "por", "spa"]);
        assert_eq!(resolve("spa", &installed, "por").unwrap().code, "spa");
        assert_eq!(
            resolve("por+eng", &installed, "por").unwrap().code,
            "por+eng"
        );
    }

    #[test]
    fn explicit_missing_language_is_a_clear_error() {
        let installed = langs(&["eng", "por"]);
        let error = resolve("fra", &installed, "por").unwrap_err();
        assert_eq!(error, ResolveError::Missing(langs(&["fra"])));
        let message = error.message();
        assert!(message.contains("tesseract-data-fra"), "{message}");
        assert!(message.contains("tesseract-ocr-fra"), "{message}");
        // Combinação com parte faltando nomeia só a parte que falta.
        let error = resolve("por+fra", &installed, "por").unwrap_err();
        assert_eq!(error, ResolveError::Missing(langs(&["fra"])));
    }

    #[test]
    fn no_languages_at_all_is_an_error() {
        assert_eq!(
            resolve("auto", &langs(&["osd"]), "por").unwrap_err(),
            ResolveError::NoLanguages
        );
        assert_eq!(
            resolve("por", &[], "por").unwrap_err(),
            ResolveError::NoLanguages
        );
    }

    #[test]
    fn options_list_installed_combinations_and_missing_saved() {
        let installed = langs(&["eng", "osd", "por"]);
        let list = options(&installed, "fra", "por");
        let values: Vec<&str> = list.iter().map(|(value, _)| value.as_str()).collect();
        assert_eq!(values, ["auto", "por", "eng", "fra", "por+eng"]);
        // O que falta aparece marcado, não some.
        assert!(list[3].1.contains("not installed") || list[3].1.contains("não"));
        // Sem Tesseract, o aviso explica a instalação.
        assert!(note_text("auto", &[], false, "por")
            .unwrap()
            .contains("tesseract-data-por"));
    }

    #[test]
    fn package_names_follow_each_distribution() {
        assert_eq!(arch_package("chi_sim"), "tesseract-data-chi_sim");
        assert_eq!(apt_package("chi_sim"), "tesseract-ocr-chi-sim");
        assert_eq!(apt_package("por"), "tesseract-ocr-por");
    }
}
