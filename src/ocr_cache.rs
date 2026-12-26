//! Cache persistente de OCR: o texto reconhecido de um documento
//! escaneado fica guardado na pasta do programa
//! (`~/.local/share/bigpdfview/ocr-cache/`, um arquivo por
//! documento), para reabrir sem reconhecer tudo de novo. O PDF
//! original nunca é alterado.
//!
//! A identidade do documento é caminho + tamanho + data de
//! modificação: arquivo que mudou no disco invalida o cache
//! sozinho, e caminho igual com conteúdo diferente não mistura.
//! Idioma diferente também não mistura: reconhecer em outro
//! idioma regrava o cache do zero (o texto antigo era de outra
//! leitura; misturar páginas de idiomas diferentes na busca e na
//! cópia seria silenciosamente errado).
//!
//! Segurança: quem chama só grava/carrega documento sem senha e
//! com cópia permitida (ver `ocr_ui`); aqui a pasta nasce 0700 e
//! cada arquivo 0600, porque texto reconhecido em claro não é
//! para outro usuário local ler. Falha de leitura/escrita nunca
//! quebra o programa: cache é conveniência, o pior caso é rodar
//! o OCR de novo.

use crate::ocr::{OcrPage, OcrWord};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::SystemTime;

/// Teto somado do cache: passou dele, os documentos menos
/// usados recentemente saem (o uso renova a data do arquivo).
pub(crate) const MAX_CACHE_BYTES: u64 = 256 * 1024 * 1024;
/// Teto de um documento só: texto de milhares de páginas cabe
/// folgado; acima disso é arquivo estranho, não cache nosso.
const MAX_FILE_BYTES: u64 = 32 * 1024 * 1024;
const MAX_PAGES: usize = 10_000;
const MAX_WORDS_PER_PAGE: usize = 20_000;
const HEADER: &str = "bigpdfview-ocr-cache 1";

/// Um cadeado por processo para ler/mesclar/gravar: duas abas do
/// mesmo documento reconhecendo páginas ao mesmo tempo não se
/// atropelam na mescla. Outro processo (segunda instância) pode
/// ainda disputar, mas a gravação atômica garante arquivo íntegro
/// — no pior caso perde-se a página de uma das gravações, nunca
/// corrompe.
static CACHE_LOCK: Mutex<()> = Mutex::new(());
static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(1);

fn lock() -> std::sync::MutexGuard<'static, ()> {
    CACHE_LOCK.lock().unwrap_or_else(|p| p.into_inner())
}

/// O que foi carregado do cache de um documento.
pub(crate) struct CachedOcr {
    pub(crate) language: String,
    pub(crate) pages: Vec<(i32, OcrPage)>,
}

pub(crate) fn cache_dir_for_home(home: &Path) -> PathBuf {
    home.join(".local/share/bigpdfview/ocr-cache")
}

/// Pasta do cache, ou `None` sem HOME: sem saber onde é a casa
/// da pessoa, não grava em "./.local/..." (mesma regra das
/// configurações).
pub(crate) fn cache_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(|home| cache_dir_for_home(Path::new(&home)))
}

/// Arquivo de cache deste caminho de documento. O nome é um
/// resumo do caminho (nunca o nome do documento, que pode ser
/// sensível e nem caber em nome de arquivo); a identidade de
/// verdade é conferida dentro do arquivo.
pub(crate) fn cache_file_for(dir: &Path, document_path: &Path) -> PathBuf {
    dir.join(format!("{}.ocr", path_digest(document_path)))
}

/// Existe cache para este documento? Só um `stat`, para o banner
/// de oferta não piscar enquanto o cache ainda carrega.
pub(crate) fn cache_exists(document_path: &Path) -> bool {
    cache_dir().is_some_and(|dir| cache_file_for(&dir, document_path).is_file())
}

/// FNV-1a de 128 bits, duas passadas com sementes diferentes.
/// Não é criptografia: é só nome de arquivo estável entre
/// execuções e versões, sem depender de crate nova. Colisão de
/// nome não mistura documentos, porque caminho/tamanho/data são
/// conferidos dentro do arquivo.
pub(crate) fn path_digest(path: &Path) -> String {
    #[cfg(unix)]
    let bytes = {
        use std::os::unix::ffi::OsStrExt;
        path.as_os_str().as_bytes().to_vec()
    };
    #[cfg(not(unix))]
    let bytes = path.to_string_lossy().into_owned().into_bytes();
    const PRIME: u128 = (1 << 88) + (1 << 8) + 0x3b;
    let digest = |seed: u128| {
        let mut hash = seed;
        for byte in &bytes {
            hash ^= u128::from(*byte);
            hash = hash.wrapping_mul(PRIME);
        }
        hash
    };
    let first = digest(0x6c62_272e_07bb_0142_62b8_2175_6295_c58d);
    let second = digest(first ^ 0x9e37_79b9_7f4a_7c15_f39c_c060_5ced_c834);
    format!("{first:032x}{second:032x}")
}

struct StoredCache {
    language: String,
    page_count: Option<i32>,
    pages: BTreeMap<i32, OcrPage>,
}

/// Carrega o cache válido deste documento. `None` para: sem
/// cache, arquivo mudou (tamanho/data), cache corrompido ou
/// grande demais — tudo segue sem cache, sem erro para a pessoa.
/// Carregar renova a data do arquivo (é o "usado recentemente"
/// da limpeza por teto).
pub(crate) fn load(
    dir: &Path,
    document_path: &Path,
    fingerprint: (u128, u64),
) -> Option<CachedOcr> {
    let _guard = lock();
    let file = cache_file_for(dir, document_path);
    let stored = read_stored(&file, document_path, fingerprint)?;
    if let Ok(handle) = std::fs::File::options().write(true).open(&file) {
        let _ = handle.set_modified(SystemTime::now());
    }
    Some(CachedOcr {
        language: stored.language,
        pages: stored.pages.into_iter().collect(),
    })
}

/// Grava a página reconhecida mesclando com o que já havia do
/// mesmo documento e idioma. Devolve se gravou; `false` é só
/// "segue sem cache" (disco cheio, documento mudou durante o
/// OCR, sem permissão de escrita), nunca erro modal.
pub(crate) fn save_page(
    dir: &Path,
    document_path: &Path,
    fingerprint: (u128, u64),
    language: &str,
    page_index: i32,
    page: &OcrPage,
    page_count: Option<i32>,
) -> bool {
    if page_index < 0 || page.words.len() > MAX_WORDS_PER_PAGE {
        return false;
    }
    // O documento mudou entre o começo do OCR e agora: o texto
    // reconhecido é do arquivo antigo, não grava sobre o novo.
    if crate::cache::file_fingerprint(document_path) != Some(fingerprint) {
        return false;
    }
    let _guard = lock();
    let file = cache_file_for(dir, document_path);
    let mut stored = read_stored(&file, document_path, fingerprint)
        .filter(|stored| stored.language == language)
        .unwrap_or(StoredCache {
            language: language.to_string(),
            page_count: None,
            pages: BTreeMap::new(),
        });
    stored.pages.insert(page_index, page.clone());
    if stored.pages.len() > MAX_PAGES {
        return false;
    }
    stored.page_count = match (stored.page_count, page_count) {
        (Some(old), Some(new)) => Some(old.max(new)),
        (old, new) => old.or(new),
    };
    let contents = serialize(document_path, fingerprint, &stored);
    if contents.len() as u64 > MAX_FILE_BYTES {
        return false;
    }
    if !write_atomically(dir, &file, contents.as_bytes()) {
        return false;
    }
    prune_to_limit(dir, MAX_CACHE_BYTES, Some(&file));
    true
}

/// Tamanho somado do cache, para as Configurações mostrarem.
pub(crate) fn total_size(dir: &Path) -> u64 {
    let _guard = lock();
    cache_files(dir).iter().map(|(_, len, _)| len).sum()
}

/// Apaga todo o cache. Devolve quantos bytes saíram; falha em
/// arquivo isolado não impede apagar os outros.
pub(crate) fn clear(dir: &Path) -> u64 {
    let _guard = lock();
    let mut freed = 0;
    for (file, len, _) in cache_files(dir) {
        if std::fs::remove_file(&file).is_ok() {
            freed += len;
        }
    }
    freed
}

/// Arquivos de cache da pasta: caminho, tamanho e data (a data é
/// a recência de uso, renovada ao carregar).
fn cache_files(dir: &Path) -> Vec<(PathBuf, u64, SystemTime)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "ocr"))
        .filter_map(|entry| {
            let metadata = entry.metadata().ok()?;
            if !metadata.is_file() {
                return None;
            }
            Some((
                entry.path(),
                metadata.len(),
                metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH),
            ))
        })
        .collect()
}

/// Limpeza por teto: apaga os menos usados recentemente até
/// caber, nunca o arquivo recém-gravado (`keep`). Temporários
/// órfãos de gravação interrompida também saem.
fn prune_to_limit(dir: &Path, limit: u64, keep: Option<&Path>) {
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let is_temp = path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with('.') && name.ends_with(".tmp"));
            if is_temp {
                let old = entry
                    .metadata()
                    .and_then(|meta| meta.modified())
                    .ok()
                    .and_then(|modified| modified.elapsed().ok())
                    .is_some_and(|age| age.as_secs() > 3600);
                if old {
                    let _ = std::fs::remove_file(&path);
                }
            }
        }
    }
    let mut files = cache_files(dir);
    let mut total: u64 = files.iter().map(|(_, len, _)| len).sum();
    if total <= limit {
        return;
    }
    files.sort_by_key(|(_, _, modified)| *modified);
    for (file, len, _) in files {
        if total <= limit {
            break;
        }
        if keep == Some(file.as_path()) {
            continue;
        }
        if std::fs::remove_file(&file).is_ok() {
            total -= len;
        }
    }
}

/// Lê e confere o arquivo guardado. Identidade ou formato que
/// não bate devolve `None` (e a próxima gravação sobrescreve).
fn read_stored(file: &Path, document_path: &Path, fingerprint: (u128, u64)) -> Option<StoredCache> {
    let metadata = std::fs::metadata(file).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_FILE_BYTES {
        return None;
    }
    let contents = std::fs::read_to_string(file).ok()?;
    parse(&contents, document_path, fingerprint)
}

fn serialize(document_path: &Path, fingerprint: (u128, u64), stored: &StoredCache) -> String {
    let mut out = String::new();
    out.push_str(HEADER);
    out.push('\n');
    out.push_str(&format!(
        "path={}\n",
        escape(&document_path.to_string_lossy())
    ));
    out.push_str(&format!("size={}\n", fingerprint.1));
    out.push_str(&format!("mtime_ns={}\n", fingerprint.0));
    out.push_str(&format!("language={}\n", escape(&stored.language)));
    if let Some(page_count) = stored.page_count {
        out.push_str(&format!("page_count={page_count}\n"));
    }
    for (page_index, page) in &stored.pages {
        out.push_str(&format!("page={page_index}\n"));
        out.push_str(&format!("text={}\n", escape(&page.text)));
        out.push_str(&format!("words={}\n", page.words.len()));
        for word in &page.words {
            let (x, y, width, height) = word.rect;
            out.push_str(&format!(
                "word={x}\t{y}\t{width}\t{height}\t{}\n",
                escape(&word.text)
            ));
        }
        out.push_str("endpage\n");
    }
    out
}

fn parse(contents: &str, document_path: &Path, fingerprint: (u128, u64)) -> Option<StoredCache> {
    let mut lines = contents.lines();
    if lines.next()? != HEADER {
        return None;
    }
    let mut path_ok = false;
    let mut size_ok = false;
    let mut mtime_ok = false;
    let mut language = None;
    let mut page_count = None;
    let mut pages = BTreeMap::new();
    let mut current: Option<(i32, String, usize, Vec<OcrWord>)> = None;
    for line in lines {
        if let Some((page_index, text, expected_words, words)) = &mut current {
            if let Some(rest) = line.strip_prefix("text=") {
                if !words.is_empty() || !text.is_empty() {
                    return None;
                }
                *text = unescape(rest)?;
            } else if let Some(rest) = line.strip_prefix("words=") {
                if !words.is_empty() || *expected_words != usize::MAX {
                    return None;
                }
                *expected_words = rest.parse::<usize>().ok()?;
                if *expected_words > MAX_WORDS_PER_PAGE {
                    return None;
                }
            } else if line == "endpage" {
                if *expected_words == usize::MAX || words.len() != *expected_words {
                    return None;
                }
                let page = OcrPage {
                    words: std::mem::take(words),
                    text: std::mem::take(text),
                };
                pages.insert(*page_index, page);
                if pages.len() > MAX_PAGES {
                    return None;
                }
                current = None;
            } else {
                let rest = line.strip_prefix("word=")?;
                if words.len() >= MAX_WORDS_PER_PAGE {
                    return None;
                }
                words.push(parse_word(rest)?);
            }
            continue;
        }
        let (key, value) = line.split_once('=')?;
        match key {
            "path" => path_ok = unescape(value)? == document_path.to_string_lossy(),
            "size" => size_ok = value.parse::<u64>().ok()? == fingerprint.1,
            "mtime_ns" => mtime_ok = value.parse::<u128>().ok()? == fingerprint.0,
            "language" => language = Some(unescape(value)?),
            "page_count" => {
                let parsed = value.parse::<i32>().ok()?;
                if parsed < 0 {
                    return None;
                }
                page_count = Some(parsed);
            }
            "page" => {
                let page_index = value.parse::<i32>().ok()?;
                if page_index < 0 {
                    return None;
                }
                // As duas linhas seguintes são texto e contagem,
                // sempre nesta ordem (formato nosso).
                current = Some((page_index, String::new(), usize::MAX, Vec::new()));
            }
            _ => return None,
        }
    }
    if current.is_some() || !path_ok || !size_ok || !mtime_ok {
        return None;
    }
    Some(StoredCache {
        language: language.filter(|language| !language.is_empty())?,
        page_count,
        pages,
    })
}

fn parse_word(rest: &str) -> Option<OcrWord> {
    let mut fields = rest.splitn(5, '\t');
    let mut number = || {
        fields
            .next()?
            .parse::<f64>()
            .ok()
            .filter(|value| value.is_finite())
    };
    let rect = (number()?, number()?, number()?, number()?);
    if rect.2 < 0.0 || rect.3 < 0.0 {
        return None;
    }
    Some(OcrWord {
        text: unescape(fields.next()?)?,
        rect,
    })
}

/// Escapa o que quebraria o formato linha a linha.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            _ => out.push(ch),
        }
    }
    out
}

fn unescape(text: &str) -> Option<String> {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next()? {
            '\\' => out.push('\\'),
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            _ => return None,
        }
    }
    Some(out)
}

/// Gravação atômica: temporário exclusivo na mesma pasta, com
/// permissões privadas, sincronizado e renomeado por cima. Quem
/// lê nunca vê arquivo pela metade.
fn write_atomically(dir: &Path, file: &Path, contents: &[u8]) -> bool {
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    let stem = file
        .file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or("ocr");
    for _ in 0..16 {
        let id = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
        let temporary = dir.join(format!(".{stem}.{}.{id}.tmp", std::process::id()));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let Ok(mut handle) = options.open(&temporary) else {
            continue;
        };
        let written = handle.write_all(contents).and_then(|()| handle.sync_all());
        drop(handle);
        if written.is_err() {
            let _ = std::fs::remove_file(&temporary);
            return false;
        }
        if std::fs::rename(&temporary, file).is_err() {
            let _ = std::fs::remove_file(&temporary);
            return false;
        }
        #[cfg(unix)]
        if let Ok(dir_handle) = std::fs::File::open(dir) {
            let _ = dir_handle.sync_all();
        }
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;

    static NEXT_DIR: AtomicU64 = AtomicU64::new(1);

    fn temp_dir(label: &str) -> PathBuf {
        let id = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "bigpdfview-ocr-cache-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    fn document(dir: &Path, name: &str, contents: &[u8]) -> (PathBuf, (u128, u64)) {
        let path = dir.join(name);
        std::fs::write(&path, contents).expect("write document");
        let fingerprint = crate::cache::file_fingerprint(&path).expect("fingerprint");
        (path, fingerprint)
    }

    fn page(text: &str) -> OcrPage {
        OcrPage {
            words: vec![OcrWord {
                text: text.to_string(),
                rect: (10.5, 20.25, 30.0, 12.0),
            }],
            text: format!("{text}\nsegunda linha\tcom tab e \\ barra"),
        }
    }

    #[test]
    fn save_and_load_roundtrip_with_escapes() {
        let dir = temp_dir("roundtrip");
        let cache = dir.join("cache");
        let (doc, fingerprint) = document(&dir, "escaneado.pdf", b"fake pdf");
        assert!(save_page(
            &cache,
            &doc,
            fingerprint,
            "por+eng",
            2,
            &page("Olá"),
            Some(5)
        ));
        let loaded = load(&cache, &doc, fingerprint).expect("cache loads");
        assert_eq!(loaded.language, "por+eng");
        assert_eq!(loaded.pages.len(), 1);
        assert_eq!(loaded.pages[0].0, 2);
        assert_eq!(loaded.pages[0].1.words[0].text, "Olá");
        assert_eq!(loaded.pages[0].1.words[0].rect, (10.5, 20.25, 30.0, 12.0));
        assert!(loaded.pages[0].1.text.contains("segunda linha\tcom tab"));
        assert!(loaded.pages[0].1.text.contains("\\ barra"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn partial_pages_merge_and_other_documents_stay_separate() {
        let dir = temp_dir("partial");
        let cache = dir.join("cache");
        let (doc, fingerprint) = document(&dir, "a.pdf", b"aaaa");
        let (other, other_fingerprint) = document(&dir, "b.pdf", b"bbbbbb");
        assert!(save_page(
            &cache,
            &doc,
            fingerprint,
            "por",
            0,
            &page("um"),
            Some(3)
        ));
        assert!(save_page(
            &cache,
            &doc,
            fingerprint,
            "por",
            2,
            &page("três"),
            Some(3)
        ));
        assert!(save_page(
            &cache,
            &other,
            other_fingerprint,
            "por",
            0,
            &page("outro"),
            Some(1)
        ));
        let loaded = load(&cache, &doc, fingerprint).expect("loads");
        let indexes: Vec<i32> = loaded.pages.iter().map(|(index, _)| *index).collect();
        assert_eq!(indexes, [0, 2], "parcial: páginas 0 e 2, falta a 1");
        let loaded_other = load(&cache, &other, other_fingerprint).expect("loads other");
        assert_eq!(loaded_other.pages[0].1.words[0].text, "outro");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn changed_file_invalidates_the_cache() {
        let dir = temp_dir("changed");
        let cache = dir.join("cache");
        let (doc, fingerprint) = document(&dir, "doc.pdf", b"versao um");
        assert!(save_page(
            &cache,
            &doc,
            fingerprint,
            "por",
            0,
            &page("um"),
            None
        ));
        // Mesmo caminho, conteúdo novo (tamanho e data mudam).
        std::fs::write(&doc, b"versao dois, bem diferente").expect("rewrite");
        let new_fingerprint = crate::cache::file_fingerprint(&doc).expect("fingerprint");
        assert_ne!(fingerprint, new_fingerprint);
        assert!(load(&cache, &doc, new_fingerprint).is_none());
        // Gravar com a identidade velha também não entra.
        assert!(!save_page(
            &cache,
            &doc,
            fingerprint,
            "por",
            1,
            &page("velho"),
            None
        ));
        // Com a identidade nova, regrava do zero.
        assert!(save_page(
            &cache,
            &doc,
            new_fingerprint,
            "por",
            0,
            &page("dois"),
            None
        ));
        let loaded = load(&cache, &doc, new_fingerprint).expect("loads new");
        assert_eq!(loaded.pages.len(), 1);
        assert_eq!(loaded.pages[0].1.words[0].text, "dois");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn different_language_rewrites_instead_of_mixing() {
        let dir = temp_dir("language");
        let cache = dir.join("cache");
        let (doc, fingerprint) = document(&dir, "doc.pdf", b"fake");
        assert!(save_page(
            &cache,
            &doc,
            fingerprint,
            "por",
            0,
            &page("ola"),
            None
        ));
        assert!(save_page(
            &cache,
            &doc,
            fingerprint,
            "spa",
            1,
            &page("hola"),
            None
        ));
        let loaded = load(&cache, &doc, fingerprint).expect("loads");
        assert_eq!(loaded.language, "spa");
        assert_eq!(loaded.pages.len(), 1, "página em português não mistura");
        assert_eq!(loaded.pages[0].0, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupted_cache_is_ignored_and_rewritten() {
        let dir = temp_dir("corrupt");
        let cache = dir.join("cache");
        let (doc, fingerprint) = document(&dir, "doc.pdf", b"fake");
        assert!(save_page(
            &cache,
            &doc,
            fingerprint,
            "por",
            0,
            &page("um"),
            None
        ));
        let file = cache_file_for(&cache, &doc);
        std::fs::write(&file, "lixo\nquebrado=sim\n").expect("corrupt");
        assert!(load(&cache, &doc, fingerprint).is_none());
        // A próxima gravação conserta sozinha.
        assert!(save_page(
            &cache,
            &doc,
            fingerprint,
            "por",
            0,
            &page("um"),
            None
        ));
        assert!(load(&cache, &doc, fingerprint).is_some());
        // Truncado no meio da página também não quebra.
        let contents = std::fs::read_to_string(&file).expect("read");
        std::fs::write(&file, &contents[..contents.len() / 2]).expect("truncate");
        assert!(load(&cache, &doc, fingerprint).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prune_removes_oldest_until_it_fits() {
        let dir = temp_dir("prune");
        let cache = dir.join("cache");
        std::fs::create_dir_all(&cache).expect("cache dir");
        let mut files = Vec::new();
        for index in 0..3 {
            let file = cache.join(format!("doc{index}.ocr"));
            std::fs::write(&file, vec![b'x'; 100]).expect("write cache file");
            let modified = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1000 + index);
            std::fs::File::options()
                .write(true)
                .open(&file)
                .expect("open")
                .set_modified(modified)
                .expect("set mtime");
            files.push(file);
        }
        prune_to_limit(&cache, 150, Some(&files[2]));
        assert!(!files[0].exists(), "mais antigo sai primeiro");
        assert!(!files[1].exists());
        assert!(files[2].exists(), "recém-gravado nunca sai");
        assert_eq!(total_size(&cache), 100);
        assert_eq!(clear(&cache), 100);
        assert_eq!(total_size(&cache), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_document_or_cache_is_quiet() {
        let dir = temp_dir("missing");
        let cache = dir.join("cache");
        let doc = dir.join("sumiu.pdf");
        assert!(load(&cache, &doc, (1, 2)).is_none());
        assert!(!save_page(
            &cache,
            &doc,
            (1, 2),
            "por",
            0,
            &page("um"),
            None
        ));
        assert_eq!(total_size(&cache), 0);
        assert_eq!(clear(&cache), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
