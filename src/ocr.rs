//! OCR sob demanda com o Tesseract do sistema (processo externo
//! opcional, nunca embutido): descoberta do programa e do idioma,
//! execução com cancelamento e leitura da saída TSV (texto +
//! caixa de cada palavra).
//!
//! O resultado vive só em memória, por documento/página, sem
//! alterar o arquivo. As caixas são guardadas em pontos da página
//! sem rotação (origem em cima), a mesma convenção da seleção.

use crate::engine::ThumbnailImage;
use crate::i18n::{tr, trf};
use crate::page_ops::PageRect;
use crate::selection::displayed_to_page;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Resolução do render para OCR: 300 dpi é o ponto em que o
/// Tesseract lê documento escaneado comum sem pesar demais.
pub const OCR_DPI: f64 = 300.0;
pub const OCR_SCALE: f64 = OCR_DPI / 72.0;

#[derive(Clone, Debug, PartialEq)]
pub struct OcrWord {
    pub text: String,
    /// Caixa em pontos da página sem rotação, origem em cima.
    pub rect: PageRect,
}

#[derive(Clone, Debug, Default)]
pub struct OcrPage {
    pub words: Vec<OcrWord>,
    /// Texto corrido reconstruído por linhas.
    pub text: String,
}

impl OcrPage {
    pub fn is_empty(&self) -> bool {
        self.words.is_empty()
    }

    /// Palavras cujo centro cai no retângulo da seleção (pontos),
    /// em ordem de leitura, com quebra quando muda de linha.
    pub fn text_in_rect(&self, rect: PageRect) -> String {
        let (x, y, width, height) = rect;
        let mut lines: Vec<String> = Vec::new();
        let mut current_y: Option<f64> = None;
        for word in &self.words {
            let (wx, wy, ww, wh) = word.rect;
            let (cx, cy) = (wx + ww / 2.0, wy + wh / 2.0);
            if cx < x || cx > x + width || cy < y || cy > y + height {
                continue;
            }
            let new_line = current_y.is_none_or(|line_y| (cy - line_y).abs() > wh.max(1.0));
            if new_line {
                lines.push(word.text.clone());
                current_y = Some(cy);
            } else if let Some(line) = lines.last_mut() {
                line.push(' ');
                line.push_str(&word.text);
            }
        }
        lines.join("\n")
    }

    /// Caixas das palavras cobertas pelo retângulo da seleção —
    /// só as do trecho arrastado, não as da página inteira.
    pub fn word_rects_in_rect(&self, rect: PageRect) -> Vec<PageRect> {
        let (x, y, width, height) = rect;
        self.words
            .iter()
            .filter(|word| {
                let (wx, wy, ww, wh) = word.rect;
                let (cx, cy) = (wx + ww / 2.0, wy + wh / 2.0);
                cx >= x && cx <= x + width && cy >= y && cy <= y + height
            })
            .map(|word| word.rect)
            .collect()
    }

    /// Ocorrências da busca no texto reconhecido, como retângulos
    /// na convenção da busca do Poppler (pontos, origem embaixo:
    /// x1, y1, x2, y2), para o destaque existente funcionar igual.
    pub fn search(
        &self,
        query: &str,
        case_sensitive: bool,
        whole_words: bool,
        page_height: f64,
    ) -> Vec<(f64, f64, f64, f64)> {
        let query = query.trim();
        if query.is_empty() || self.words.is_empty() {
            return Vec::new();
        }
        // Texto das palavras unidas por espaço, com o intervalo de
        // caracteres de cada palavra para voltar às caixas.
        let mut joined = String::new();
        let mut spans: Vec<(usize, usize)> = Vec::new();
        for (index, word) in self.words.iter().enumerate() {
            if index > 0 {
                joined.push(' ');
            }
            let start = joined.chars().count();
            joined.push_str(&word.text);
            spans.push((start, joined.chars().count()));
        }
        let haystack: Vec<char> = if case_sensitive {
            joined.chars().collect()
        } else {
            joined.to_lowercase().chars().collect()
        };
        let needle: Vec<char> = if case_sensitive {
            query.chars().collect()
        } else {
            query.to_lowercase().chars().collect()
        };
        if needle.is_empty() || needle.len() > haystack.len() {
            return Vec::new();
        }
        let mut rects = Vec::new();
        let mut at = 0;
        while at + needle.len() <= haystack.len() {
            if haystack[at..at + needle.len()] == needle[..] {
                let end = at + needle.len();
                let boundary_ok = !whole_words
                    || ((at == 0 || !haystack[at - 1].is_alphanumeric())
                        && (end >= haystack.len() || !haystack[end].is_alphanumeric()));
                if boundary_ok {
                    let covered: Vec<&OcrWord> = self
                        .words
                        .iter()
                        .zip(&spans)
                        .filter(|(_, (start, stop))| *start < end && *stop > at)
                        .map(|(word, _)| word)
                        .collect();
                    if let Some(rect) = union_rects(&covered) {
                        let (x, y, width, height) = rect;
                        rects.push((x, page_height - (y + height), x + width, page_height - y));
                    }
                    at = end;
                    continue;
                }
            }
            at += 1;
        }
        rects
    }
}

/// Junta o texto próprio do PDF com o reconhecido, para copiar
/// página mista inteira (cabeçalho digital + corpo escaneado). O
/// OCR já lê o cabeçalho na imagem, então linha própria que já
/// está no reconhecido não entra de novo; linha própria que o OCR
/// não leu (carimbo pequeno, logo com texto) entra antes do corpo.
pub fn merge_copy_text(own_text: &str, ocr_text: &str) -> String {
    let own = own_text.trim();
    let ocr = ocr_text.trim();
    if own.is_empty() {
        return ocr.to_string();
    }
    if ocr.is_empty() {
        return own.to_string();
    }
    let normalized_ocr = normalize_for_merge(ocr);
    let missing: Vec<&str> = own
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .filter(|line| !normalized_ocr.contains(&normalize_for_merge(line)))
        .collect();
    if missing.is_empty() {
        ocr.to_string()
    } else {
        format!("{}\n{}", missing.join("\n"), ocr)
    }
}

fn normalize_for_merge(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn union_rects(words: &[&OcrWord]) -> Option<PageRect> {
    let first = words.first()?;
    let (mut x1, mut y1, mut x2, mut y2) = (
        first.rect.0,
        first.rect.1,
        first.rect.0 + first.rect.2,
        first.rect.1 + first.rect.3,
    );
    for word in &words[1..] {
        x1 = x1.min(word.rect.0);
        y1 = y1.min(word.rect.1);
        x2 = x2.max(word.rect.0 + word.rect.2);
        y2 = y2.max(word.rect.1 + word.rect.3);
    }
    Some((x1, y1, x2 - x1, y2 - y1))
}

/// Lê a saída TSV do Tesseract (`tesseract imagem stdout tsv`):
/// uma linha por elemento, palavra é nível 5 com texto e caixa
/// em pixels da imagem renderizada. Linhas malformadas são
/// ignoradas, nunca derrubam o OCR inteiro.
pub fn parse_tsv(tsv: &str, image_scale: f64, page_size: (f64, f64), rotation: i32) -> OcrPage {
    let mut words = Vec::new();
    let mut lines: Vec<String> = Vec::new();
    let mut current_line: Option<(String, String, String)> = None;
    for row in tsv.lines().skip(1) {
        let fields: Vec<&str> = row.split('\t').collect();
        if fields.len() < 12 || fields[0] != "5" {
            continue;
        }
        let text = fields[11].trim();
        if text.is_empty() {
            continue;
        }
        let number = |index: usize| fields[index].trim().parse::<f64>().unwrap_or(0.0);
        let (left, top, width, height) = (number(6), number(7), number(8), number(9));
        if width <= 0.0 || height <= 0.0 || image_scale <= 0.0 {
            continue;
        }
        // Caixa em pixels da imagem (com a rotação de exibição)
        // → pontos girados → pontos da página sem rotação.
        let displayed = (
            left / image_scale,
            top / image_scale,
            width / image_scale,
            height / image_scale,
        );
        let a = displayed_to_page(
            (displayed.0, displayed.1),
            page_size.0,
            page_size.1,
            rotation,
            false,
        );
        let b = displayed_to_page(
            (displayed.0 + displayed.2, displayed.1 + displayed.3),
            page_size.0,
            page_size.1,
            rotation,
            false,
        );
        let rect = (
            a.0.min(b.0),
            a.1.min(b.1),
            (b.0 - a.0).abs(),
            (b.1 - a.1).abs(),
        );
        let line_key = (
            fields[2].to_string(),
            fields[3].to_string(),
            fields[4].to_string(),
        );
        if current_line.as_ref() != Some(&line_key) {
            lines.push(text.to_string());
            current_line = Some(line_key);
        } else if let Some(line) = lines.last_mut() {
            line.push(' ');
            line.push_str(text);
        }
        words.push(OcrWord {
            text: text.to_string(),
            rect,
        });
    }
    OcrPage {
        text: lines.join("\n"),
        words,
    }
}

/// O Tesseract do sistema, se estiver instalado (procura no PATH,
/// como o programa da pessoa enxerga).
pub fn find_tesseract() -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    std::env::split_paths(&path_var)
        .map(|dir| dir.join("tesseract"))
        .find(|candidate| is_executable(candidate))
}

fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path)
            .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

/// Idiomas instalados (`tesseract --list-langs`): a primeira
/// linha é o cabeçalho, o resto é um idioma por linha.
pub fn parse_languages(output: &str) -> Vec<String> {
    output
        .lines()
        .skip(1)
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
}

pub fn available_languages(tesseract: &Path) -> Vec<String> {
    // O Tesseract escreve a lista no stderr nas versões atuais e
    // no stdout nas antigas. Cada fluxo é lido separado: juntar
    // os dois comia o primeiro idioma quando o cabeçalho vinha
    // num fluxo e a lista no outro.
    match std::process::Command::new(tesseract)
        .arg("--list-langs")
        .output()
    {
        Ok(output) => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            let from_stdout = parse_languages(&stdout);
            if !from_stdout.is_empty() {
                return from_stdout;
            }
            let from_stderr = parse_languages(&stderr);
            if !from_stderr.is_empty() {
                return from_stderr;
            }
            // Sem cabeçalho reconhecível: linhas que parecem
            // código de idioma, dos dois fluxos.
            format!("{stdout}\n{stderr}")
                .lines()
                .map(str::trim)
                .filter(|line| {
                    !line.is_empty()
                        && line.len() <= 12
                        && line.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                })
                .map(str::to_string)
                .collect()
        }
        Err(_) => Vec::new(),
    }
}

/// Mensagem honesta quando o Tesseract não está instalado.
pub fn tesseract_missing_message() -> String {
    tr("Text recognition (OCR) uses the Tesseract program, which is not installed on this computer. To install it on Ubuntu/Debian, run in the terminal: sudo apt install tesseract-ocr tesseract-ocr-por — then come back here and try again. The document stays open as usual.")
}

/// Roda o Tesseract sobre o PNG da página e devolve o TSV.
/// Processo externo com teto de tempo e cancelamento: cancelar
/// mata o processo, nunca trava a tela nem deixa órfão.
pub fn run_tesseract(
    tesseract: &Path,
    png_path: &Path,
    language: &str,
    cancel: &AtomicBool,
) -> Result<String, String> {
    // Saídas em temporários privados na mesma pasta do PNG (que já
    // é pasta privada desta execução): nome imprevisível, criação
    // exclusiva, sem seguir link plantado, sem misturar abas.
    let temp_dir = png_path.parent().unwrap_or_else(|| Path::new("."));
    let (output_path, output_file) =
        crate::temp_file::create_private_temp(temp_dir, "output-", ".tsv").map_err(|error| {
            trf(
                "Could not prepare OCR: {error}",
                &[("error", error.to_string())],
            )
        })?;
    let (error_path, error_file) =
        crate::temp_file::create_private_temp(temp_dir, "error-", ".txt").map_err(|error| {
            trf(
                "Could not prepare OCR: {error}",
                &[("error", error.to_string())],
            )
        })?;
    let mut child = std::process::Command::new(tesseract)
        .arg(png_path)
        .arg("stdout")
        .arg("-l")
        .arg(language)
        .arg("--psm")
        .arg("3")
        .arg("tsv")
        .stdout(output_file)
        .stderr(error_file)
        .spawn()
        .map_err(|error| {
            cleanup(&output_path, &error_path);
            trf(
                "Could not start Tesseract: {error}. {missing}",
                &[
                    ("error", error.to_string()),
                    ("missing", tesseract_missing_message()),
                ],
            )
        })?;
    let deadline = Instant::now() + Duration::from_secs(180);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if cancel.load(Ordering::Relaxed) {
                    let _ = child.kill();
                    let _ = child.wait();
                    cleanup(&output_path, &error_path);
                    return Err(tr("OCR cancelled."));
                }
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    cleanup(&output_path, &error_path);
                    return Err(tr(
                        "OCR took too long and was interrupted. Try again; if it keeps happening, the page may be too heavy.",
                    ));
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(error) => {
                cleanup(&output_path, &error_path);
                return Err(trf(
                    "OCR was interrupted: {error}",
                    &[("error", error.to_string())],
                ));
            }
        }
    };
    let tsv = std::fs::read_to_string(&output_path).unwrap_or_default();
    let stderr = std::fs::read_to_string(&error_path).unwrap_or_default();
    cleanup(&output_path, &error_path);
    if !status.success() {
        let detail = stderr
            .trim()
            .lines()
            .last()
            .map(str::to_string)
            .unwrap_or_else(|| tr("no detail"));
        return Err(trf(
            "Tesseract could not recognize the text on this page: {detail}",
            &[("detail", detail)],
        ));
    }
    Ok(tsv)
}

fn cleanup(first: &Path, second: &Path) {
    let _ = std::fs::remove_file(first);
    let _ = std::fs::remove_file(second);
}

/// Pixels da página (ARGB32 do Cairo) como PNG em memória:
/// serve ao OCR (arquivo temporário) e a exportar a página.
pub fn encode_png(image: ThumbnailImage) -> Result<Vec<u8>, String> {
    // Consome a imagem: clonar os pixels só para codificar era um
    // pico de 2× a página no OCR/exportação.
    let surface = gtk4::cairo::ImageSurface::create_for_data(
        image.pixels,
        gtk4::cairo::Format::ARgb32,
        image.width,
        image.height,
        image.stride,
    )
    .map_err(|error| error.to_string())?;
    let mut png = Vec::new();
    surface
        .write_to_png(&mut png)
        .map_err(|error| error.to_string())?;
    Ok(png)
}

#[cfg(test)]
mod tests {
    use super::{
        available_languages, merge_copy_text, parse_languages, parse_tsv, run_tesseract, OcrPage,
        OcrWord,
    };

    const TSV: &str = "level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext\n\
        1\t1\t0\t0\t0\t0\t0\t0\t2480\t3508\t-1\t\n\
        5\t1\t1\t1\t1\t1\t300\t300\t600\t80\t96\tDocumento\n\
        5\t1\t1\t1\t1\t2\t950\t300\t700\t80\t95\tescaneado\n\
        5\t1\t1\t1\t2\t1\t300\t500\t500\t80\t94\tTexto\n\
        5\t1\t1\t1\t2\t2\t850\t500\t800\t80\t93\treconhecido\n\
        linha quebrada\n\
        5\t1\t1\t1\t2\t3\t0\t0\t0\t0\t10\t\n";

    #[test]
    fn tsv_words_lines_and_boxes_are_parsed() {
        // Escala 300/72: 300 px = 72 pt.
        let page = parse_tsv(TSV, 300.0 / 72.0, (595.0, 842.0), 0);
        assert_eq!(page.words.len(), 4);
        assert_eq!(page.text, "Documento escaneado\nTexto reconhecido");
        let first = &page.words[0];
        assert!((first.rect.0 - 72.0).abs() < 0.01);
        assert!((first.rect.1 - 72.0).abs() < 0.01);
        assert!((first.rect.2 - 144.0).abs() < 0.01);
    }

    #[test]
    fn ocr_search_finds_phrase_and_converts_to_search_rect() {
        let page = parse_tsv(TSV, 300.0 / 72.0, (595.0, 842.0), 0);
        let rects = page.search("texto reconhecido", false, false, 842.0);
        assert_eq!(rects.len(), 1);
        let (x1, y1, x2, y2) = rects[0];
        assert!(x1 < x2 && y1 < y2);
        // Origem embaixo: a linha está perto do topo (y alto).
        assert!(y2 > 700.0, "y2={y2}");
        assert!(page.search("inexistente", false, false, 842.0).is_empty());
        assert!(page.search("Texto", true, true, 842.0).len() == 1);
        assert!(page.search("texto", true, true, 842.0).is_empty());
    }

    #[test]
    fn ocr_text_in_rect_copies_only_covered_words() {
        let page = OcrPage {
            words: vec![
                OcrWord {
                    text: "Um".into(),
                    rect: (0.0, 0.0, 20.0, 10.0),
                },
                OcrWord {
                    text: "dois".into(),
                    rect: (30.0, 0.0, 30.0, 10.0),
                },
                OcrWord {
                    text: "três".into(),
                    rect: (0.0, 30.0, 30.0, 10.0),
                },
            ],
            text: "Um dois\ntrês".into(),
        };
        assert_eq!(page.text_in_rect((0.0, 0.0, 100.0, 20.0)), "Um dois");
        assert_eq!(page.text_in_rect((0.0, 0.0, 100.0, 100.0)), "Um dois\ntrês");
        assert_eq!(page.text_in_rect((200.0, 200.0, 10.0, 10.0)), "");
    }

    #[test]
    fn mixed_page_copy_merges_header_and_body_without_duplicating() {
        // Cabeçalho digital que o OCR também leu: entra uma vez.
        let merged = merge_copy_text(
            "Cabecalho digital pagina 1",
            "Cabecalho digital pagina 1\nCorpo escaneado reconhecido",
        );
        assert_eq!(
            merged,
            "Cabecalho digital pagina 1\nCorpo escaneado reconhecido"
        );
        // Cabeçalho que o OCR não leu: entra antes do corpo.
        let merged = merge_copy_text(
            "Protocolo 12345",
            "Corpo escaneado reconhecido\nSegunda linha",
        );
        assert_eq!(
            merged,
            "Protocolo 12345\nCorpo escaneado reconhecido\nSegunda linha"
        );
        assert_eq!(merge_copy_text("", "só OCR"), "só OCR");
        assert_eq!(merge_copy_text("só próprio", ""), "só próprio");
        assert_eq!(merge_copy_text("  ", " "), "");
    }

    #[test]
    fn ocr_word_rects_cover_only_the_dragged_part() {
        let page = OcrPage {
            words: vec![
                OcrWord {
                    text: "Um".into(),
                    rect: (0.0, 0.0, 20.0, 10.0),
                },
                OcrWord {
                    text: "dois".into(),
                    rect: (30.0, 0.0, 30.0, 10.0),
                },
                OcrWord {
                    text: "três".into(),
                    rect: (0.0, 30.0, 30.0, 10.0),
                },
            ],
            text: "Um dois\ntrês".into(),
        };
        assert_eq!(page.word_rects_in_rect((0.0, 0.0, 25.0, 20.0)).len(), 1);
        assert_eq!(page.word_rects_in_rect((0.0, 0.0, 100.0, 100.0)).len(), 3);
        assert!(page
            .word_rects_in_rect((200.0, 200.0, 10.0, 10.0))
            .is_empty());
    }

    #[test]
    fn language_list_is_parsed() {
        let langs = parse_languages("List of available languages (3):\neng\nosd\npor\n");
        assert_eq!(langs, vec!["eng", "osd", "por"]);
    }

    /// Dublê fiel do Tesseract: lista idiomas no stderr como o
    /// real e grava os argumentos recebidos, para provar que o
    /// idioma escolhido (inclusive combinação) chega no `-l`.
    #[test]
    fn tesseract_double_receives_chosen_language() {
        let dir =
            std::env::temp_dir().join(format!("bigpdfview-ocr-double-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let argv_file = dir.join("argv.txt");
        let double = dir.join("tesseract");
        std::fs::write(
            &double,
            format!(
                "#!/bin/sh\n\
                 if [ \"$1\" = \"--list-langs\" ]; then\n\
                 echo 'List of available languages (4):' >&2\n\
                 echo 'eng' >&2\n\
                 echo 'osd' >&2\n\
                 echo 'por' >&2\n\
                 echo 'spa' >&2\n\
                 exit 0\n\
                 fi\n\
                 printf '%s\\n' \"$@\" > '{}'\n\
                 printf 'level\\tpage_num\\tblock_num\\tpar_num\\tline_num\\tword_num\\tleft\\ttop\\twidth\\theight\\tconf\\ttext\\n'\n\
                 printf '5\\t1\\t1\\t1\\t1\\t1\\t300\\t300\\t600\\t80\\t96\\tHola\\n'\n",
                argv_file.display()
            ),
        )
        .expect("write double");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&double, std::fs::Permissions::from_mode(0o755))
                .expect("chmod double");
        }
        let languages = available_languages(&double);
        assert_eq!(languages, vec!["eng", "osd", "por", "spa"]);
        let resolved = crate::ocr_language::resolve("spa+eng", &languages, "por")
            .expect("resolve combination");
        let png_path = dir.join("page.png");
        std::fs::write(&png_path, b"fake png").expect("write png");
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let tsv = run_tesseract(&double, &png_path, &resolved.code, &cancel).expect("run ocr");
        assert!(tsv.contains("Hola"));
        let argv = std::fs::read_to_string(&argv_file).expect("read argv");
        let args: Vec<&str> = argv.lines().collect();
        let at = args
            .iter()
            .position(|arg| *arg == "-l")
            .expect("-l present");
        assert_eq!(args[at + 1], "spa+eng");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
