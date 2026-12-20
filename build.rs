//! Compila os ícones embutidos (icons/) num GResource e as
//! traduções de `po/` num catálogo Rust embutido no binário, para o
//! programa falar o idioma do usuário sem depender de arquivos
//! soltos. Os `.po` são gettext padrão: quem traduz usa as
//! ferramentas de sempre (Poedit, msgmerge) e o pacote também
//! instala os `.mo` em /usr/share/locale.

use std::collections::BTreeMap;
use std::path::Path;

fn main() {
    // Sem isto, ícone novo/alterado não entra no GResource em
    // build incremental e aparece quebrado na janela. Um aviso
    // por arquivo: o da pasta só dispara ao criar/apagar arquivo,
    // não ao editar o conteúdo de um ícone existente.
    println!("cargo:rerun-if-changed=icons/bigpdfview.gresource.xml");
    if let Ok(entries) = std::fs::read_dir("icons/scalable/actions") {
        for entry in entries.flatten() {
            println!("cargo:rerun-if-changed={}", entry.path().display());
        }
    }
    // O ícone oficial também vive no GResource (tela vazia e
    // Sobre): editar o SVG/PNG tem que recompilar o recurso.
    println!("cargo:rerun-if-changed=icons/scalable/apps/io.bigpdfview.BigPDFView.svg");
    println!("cargo:rerun-if-changed=icons/256x256/apps/io.bigpdfview.BigPDFView.png");
    glib_build_tools::compile_resources(
        &["icons"],
        "icons/bigpdfview.gresource.xml",
        "bigpdfview.gresource",
    );
    compile_translations();
}

fn compile_translations() {
    println!("cargo:rerun-if-changed=po");
    let linguas = std::fs::read_to_string("po/LINGUAS").unwrap_or_default();
    let mut out = String::from(
        "/// Catálogos embutidos gerados de po/*.po pelo build.rs.\n\
         pub(crate) static EMBEDDED: &[(&str, &[(&str, &str)])] = &[\n",
    );
    for lang in linguas.split_whitespace() {
        let path = format!("po/{lang}.po");
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|_| panic!("tradução listada em po/LINGUAS não encontrada: {path}"));
        let entries = parse_po(&text);
        out.push_str(&format!("    ({lang:?}, &[\n"));
        for (msgid, msgstr) in &entries {
            out.push_str(&format!("        ({msgid:?}, {msgstr:?}),\n"));
        }
        out.push_str("    ]),\n");
    }
    out.push_str("];\n");
    let dest = Path::new(&std::env::var("OUT_DIR").expect("OUT_DIR")).join("catalogs.rs");
    std::fs::write(dest, out).expect("escrever catalogs.rs");
}

/// Parser mínimo de .po: msgid, msgid_plural e msgstr/msgstr[n],
/// com strings quebradas em várias linhas. Formas plurais são
/// guardadas juntas, separadas por '\0', na ordem do arquivo.
fn parse_po(text: &str) -> BTreeMap<String, String> {
    let mut entries = BTreeMap::new();
    let mut msgid: Option<String> = None;
    let mut forms: Vec<String> = Vec::new();
    let mut current: Option<Current> = None;

    #[derive(PartialEq)]
    enum Current {
        Id,
        PluralId,
        Str(usize),
    }

    fn flush(
        msgid: &mut Option<String>,
        forms: &mut Vec<String>,
        entries: &mut BTreeMap<String, String>,
    ) {
        if let Some(id) = msgid.take() {
            if !id.is_empty() && forms.iter().any(|form| !form.is_empty()) {
                entries.insert(id, forms.join("\0"));
            }
        }
        forms.clear();
    }

    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            flush(&mut msgid, &mut forms, &mut entries);
            current = None;
            continue;
        }
        if line.starts_with('#') {
            continue;
        }
        if let Some(rest) = line.strip_prefix("msgid_plural") {
            current = Some(Current::PluralId);
            let _ = unquote(rest.trim());
        } else if let Some(rest) = line.strip_prefix("msgid") {
            flush(&mut msgid, &mut forms, &mut entries);
            msgid = Some(unquote(rest.trim()));
            current = Some(Current::Id);
        } else if let Some(rest) = line.strip_prefix("msgstr[") {
            let index: usize = rest
                .split(']')
                .next()
                .and_then(|n| n.parse().ok())
                .unwrap_or(0);
            if forms.len() <= index {
                forms.resize(index + 1, String::new());
            }
            forms[index] = unquote(rest.split_once(' ').map(|x| x.1).unwrap_or("").trim());
            current = Some(Current::Str(index));
        } else if let Some(rest) = line.strip_prefix("msgstr") {
            if forms.is_empty() {
                forms.push(String::new());
            }
            forms[0] = unquote(rest.trim());
            current = Some(Current::Str(0));
        } else if line.starts_with('"') {
            let piece = unquote(line);
            match &current {
                Some(Current::Id) => {
                    if let Some(id) = &mut msgid {
                        id.push_str(&piece);
                    }
                }
                Some(Current::Str(index)) => {
                    if let Some(form) = forms.get_mut(*index) {
                        form.push_str(&piece);
                    }
                }
                _ => {}
            }
        }
    }
    flush(&mut msgid, &mut forms, &mut entries);
    entries
}

/// Desfaz as aspas e escapes de uma string do .po.
fn unquote(raw: &str) -> String {
    let raw = raw.trim();
    let inner = raw
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .unwrap_or(raw);
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('r') => out.push('\r'),
                Some(other) => out.push(other),
                None => out.push('\\'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}
