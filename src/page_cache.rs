//! Página lembrada em disco: a última página mostrada de cada
//! documento fica guardada na pasta do programa
//! (`~/.local/share/bigpdfview/page-cache/`, um arquivo por
//! documento), para reabrir mostrando a página na hora em vez
//! de decodificar a imagem da capa de novo (medido no poemas:
//! ~190 ms de decode Flate a cada abertura, em qualquer motor).
//! O PDF original nunca é alterado, e a impressão nunca usa
//! estes pixels — são só para a tela, como o raster guardado
//! em memória.
//!
//! A identidade do documento é caminho + tamanho + data de
//! modificação: arquivo que mudou no disco invalida sozinho.
//! Segurança, mesma regra do cache de OCR: quem chama só
//! grava/carrega documento sem senha e com cópia permitida;
//! a pasta nasce 0700 e cada arquivo 0600. Falha de
//! leitura/escrita nunca quebra o programa: o pior caso é
//! renderizar de novo.

use crate::engine::CachedRaster;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::SystemTime;

/// Teto somado: passou dele, os documentos menos usados
/// recentemente saem (o uso renova a data do arquivo).
pub(crate) const MAX_CACHE_BYTES: u64 = 128 * 1024 * 1024;
/// Teto de uma página só: página de ajuste cabe folgada;
/// zoom gigante não vira arquivo gigante.
const MAX_PIXEL_BYTES: usize = 16 * 1024 * 1024;
const MAGIC: &[u8; 8] = b"BPVPGC01";

/// Ligado nas Configurações. Começa ligado (o padrão); a tela
/// sincroniza ao carregar/salvar as configurações, porque a
/// thread do serviço não lê a cópia em memória da interface.
/// Nos testes começa desligado: suíte não grava na casa de
/// quem roda — quem mede liga com pasta própria.
static ENABLED: AtomicBool = AtomicBool::new(!cfg!(test));
static SAVE_LOCK: Mutex<()> = Mutex::new(());
static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(1);

pub(crate) fn set_enabled(enabled: bool) {
    ENABLED.store(enabled, Ordering::Relaxed);
}

pub(crate) fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

pub(crate) fn cache_dir_for_home(home: &Path) -> PathBuf {
    home.join(".local/share/bigpdfview/page-cache")
}

/// Pasta do cache: `BIGPDFVIEW_PAGE_CACHE_DIR` quando definida
/// (medição/teste com pasta própria), senão a da casa. Sem
/// HOME não grava em "./.local/...".
pub(crate) fn cache_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("BIGPDFVIEW_PAGE_CACHE_DIR").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(|home| cache_dir_for_home(Path::new(&home)))
}

fn cache_file_for(dir: &Path, document_path: &Path) -> PathBuf {
    dir.join(format!(
        "{}.page",
        crate::ocr_cache::path_digest(document_path)
    ))
}

struct Header {
    page_index: i32,
    rotation: i32,
    scale: f64,
    width: i32,
    height: i32,
    stride: i32,
    pixels_len: usize,
}

/// Lê e confere o cabeçalho (identidade, página, rotação) sem
/// ler os pixels: miniatura de outra página não paga a leitura
/// da página guardada. Devolve o cabeçalho e o arquivo já
/// posicionado no começo dos pixels.
fn read_header(
    dir: &Path,
    document_path: &Path,
    fingerprint: (u128, u64),
    page_index: i32,
    rotation: i32,
) -> Option<(Header, std::fs::File)> {
    let mut file = std::fs::File::open(cache_file_for(dir, document_path)).ok()?;
    let mut fixed = [0_u8; 8 + 16 + 8 + 4];
    file.read_exact(&mut fixed).ok()?;
    if &fixed[..8] != MAGIC {
        return None;
    }
    let mtime = u128::from_le_bytes(fixed[8..24].try_into().ok()?);
    let size = u64::from_le_bytes(fixed[24..32].try_into().ok()?);
    if (mtime, size) != fingerprint {
        return None;
    }
    let path_len = u32::from_le_bytes(fixed[32..36].try_into().ok()?) as usize;
    if path_len > 64 * 1024 {
        return None;
    }
    let mut path_bytes = vec![0_u8; path_len];
    file.read_exact(&mut path_bytes).ok()?;
    #[cfg(unix)]
    let stored_path = {
        use std::os::unix::ffi::OsStrExt;
        std::ffi::OsStr::from_bytes(&path_bytes)
    };
    #[cfg(not(unix))]
    let stored_path = std::ffi::OsStr::new(&String::from_utf8_lossy(&path_bytes));
    if Path::new(stored_path) != document_path {
        return None;
    }
    let mut rest = [0_u8; 4 + 4 + 8 + 4 + 4 + 4 + 8];
    file.read_exact(&mut rest).ok()?;
    let header = Header {
        page_index: i32::from_le_bytes(rest[0..4].try_into().ok()?),
        rotation: i32::from_le_bytes(rest[4..8].try_into().ok()?),
        scale: f64::from_bits(u64::from_le_bytes(rest[8..16].try_into().ok()?)),
        width: i32::from_le_bytes(rest[16..20].try_into().ok()?),
        height: i32::from_le_bytes(rest[20..24].try_into().ok()?),
        stride: i32::from_le_bytes(rest[24..28].try_into().ok()?),
        pixels_len: usize::try_from(u64::from_le_bytes(rest[28..36].try_into().ok()?)).ok()?,
    };
    if header.page_index != page_index || header.rotation != rotation {
        return None;
    }
    let expected = (header.stride as usize).checked_mul(header.height as usize)?;
    if header.width <= 0
        || header.height <= 0
        || header.stride < header.width.checked_mul(4)?
        || !header.scale.is_finite()
        || header.scale <= 0.0
        || header.pixels_len != expected
        || header.pixels_len > MAX_PIXEL_BYTES
    {
        return None;
    }
    Some((header, file))
}

/// A página guardada deste documento, se for esta página e
/// rotação e o arquivo não tiver mudado. `None` segue sem
/// cache, sem erro para a pessoa. Carregar renova a data do
/// arquivo (recência para a limpeza por teto).
pub(crate) fn load(
    dir: &Path,
    document_path: &Path,
    fingerprint: (u128, u64),
    page_index: i32,
    rotation: i32,
) -> Option<CachedRaster> {
    let (header, mut file) = read_header(dir, document_path, fingerprint, page_index, rotation)?;
    let mut pixels = vec![0_u8; header.pixels_len];
    file.read_exact(&mut pixels).ok()?;
    if let Ok(handle) = std::fs::File::options()
        .write(true)
        .open(cache_file_for(dir, document_path))
    {
        let _ = handle.set_modified(SystemTime::now());
    }
    Some(CachedRaster {
        page_index: header.page_index,
        rotation: header.rotation,
        scale: header.scale,
        width: header.width,
        height: header.height,
        stride: header.stride,
        pixels,
    })
}

/// Grava a página mostrada fora da thread do serviço: escrever
/// ~1 MB não pode segurar a próxima página. Mesma página em
/// escala igual ou maior já guardada não regrava (zoom menor
/// não substitui o raster maior).
pub(crate) fn save_async(
    document_path: PathBuf,
    fingerprint: (u128, u64),
    page: &crate::engine::RenderedPage,
) {
    if page.pixels.len() > MAX_PIXEL_BYTES || page.pixels.is_empty() {
        return;
    }
    let Some(dir) = cache_dir() else { return };
    let raster = CachedRaster {
        page_index: page.page_index,
        rotation: page.rotation,
        scale: page.scale,
        width: page.width,
        height: page.height,
        stride: page.stride,
        pixels: page.pixels.clone(),
    };
    let _ = std::thread::Builder::new()
        .name("bigpdfview-page-cache".into())
        .spawn(move || {
            save(&dir, &document_path, fingerprint, &raster);
        });
}

/// Gravação síncrona (a thread de `save_async` e os testes).
pub(crate) fn save(
    dir: &Path,
    document_path: &Path,
    fingerprint: (u128, u64),
    raster: &CachedRaster,
) -> bool {
    if raster.pixels.len() > MAX_PIXEL_BYTES || raster.pixels.is_empty() {
        return false;
    }
    // O documento mudou entre renderizar e gravar: os pixels
    // são do arquivo antigo, não grava sobre o novo.
    if crate::cache::file_fingerprint(document_path) != Some(fingerprint) {
        return false;
    }
    let _guard = SAVE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    if let Some((header, _)) = read_header(
        dir,
        document_path,
        fingerprint,
        raster.page_index,
        raster.rotation,
    ) {
        if header.scale >= raster.scale * 0.97 {
            return false;
        }
    }
    #[cfg(unix)]
    let path_bytes = {
        use std::os::unix::ffi::OsStrExt;
        document_path.as_os_str().as_bytes().to_vec()
    };
    #[cfg(not(unix))]
    let path_bytes = document_path.to_string_lossy().into_owned().into_bytes();
    let mut contents = Vec::with_capacity(72 + path_bytes.len() + raster.pixels.len());
    contents.extend_from_slice(MAGIC);
    contents.extend_from_slice(&fingerprint.0.to_le_bytes());
    contents.extend_from_slice(&fingerprint.1.to_le_bytes());
    contents.extend_from_slice(&(path_bytes.len() as u32).to_le_bytes());
    contents.extend_from_slice(&path_bytes);
    contents.extend_from_slice(&raster.page_index.to_le_bytes());
    contents.extend_from_slice(&raster.rotation.to_le_bytes());
    contents.extend_from_slice(&raster.scale.to_bits().to_le_bytes());
    contents.extend_from_slice(&raster.width.to_le_bytes());
    contents.extend_from_slice(&raster.height.to_le_bytes());
    contents.extend_from_slice(&raster.stride.to_le_bytes());
    contents.extend_from_slice(&(raster.pixels.len() as u64).to_le_bytes());
    contents.extend_from_slice(&raster.pixels);
    let file = cache_file_for(dir, document_path);
    if !write_atomically(dir, &file, &contents) {
        return false;
    }
    prune_to_limit(dir, MAX_CACHE_BYTES, Some(&file));
    true
}

fn write_atomically(dir: &Path, file: &Path, contents: &[u8]) -> bool {
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    let temp = dir.join(format!(
        ".tmp-{}-{}",
        std::process::id(),
        NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed)
    ));
    let written = (|| -> std::io::Result<()> {
        let mut handle = std::fs::File::create(&temp)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = handle.set_permissions(std::fs::Permissions::from_mode(0o600));
        }
        handle.write_all(contents)?;
        handle.sync_all()
    })();
    if written.is_err() || std::fs::rename(&temp, file).is_err() {
        let _ = std::fs::remove_file(&temp);
        return false;
    }
    true
}

fn cache_files(dir: &Path) -> Vec<(PathBuf, u64, SystemTime)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "page"))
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

fn prune_to_limit(dir: &Path, limit: u64, keep: Option<&Path>) {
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
            total = total.saturating_sub(len);
        }
    }
}

/// Tamanho somado, para as Configurações mostrarem.
pub(crate) fn total_size(dir: &Path) -> u64 {
    cache_files(dir).iter().map(|(_, len, _)| len).sum()
}

/// Apaga todo o cache. Devolve quantos bytes saíram.
pub(crate) fn clear(dir: &Path) -> u64 {
    let _guard = SAVE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let mut freed = 0;
    for (file, len, _) in cache_files(dir) {
        if std::fs::remove_file(&file).is_ok() {
            freed += len;
        }
    }
    freed
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;

    fn temp_dir(label: &str) -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let dir = std::env::temp_dir().join(format!(
            "bigpdfview-page-cache-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn raster(page_index: i32, scale: f64) -> CachedRaster {
        CachedRaster {
            page_index,
            rotation: 0,
            scale,
            width: 2,
            height: 2,
            stride: 8,
            pixels: vec![7_u8; 16],
        }
    }

    #[test]
    fn saved_page_loads_back_and_changed_file_invalidates() {
        let dir = temp_dir("roundtrip");
        let document = dir.join("doc.pdf");
        std::fs::write(&document, b"%PDF-fake").unwrap();
        let fingerprint = crate::cache::file_fingerprint(&document).unwrap();
        assert!(save(&dir, &document, fingerprint, &raster(0, 0.5)));
        let loaded = load(&dir, &document, fingerprint, 0, 0).expect("guardada");
        assert_eq!(loaded.pixels, vec![7_u8; 16]);
        assert_eq!(loaded.scale, 0.5);
        // Outra página/rotação não mistura.
        assert!(load(&dir, &document, fingerprint, 1, 0).is_none());
        assert!(load(&dir, &document, fingerprint, 0, 90).is_none());
        // Arquivo mudou: impressão diferente não carrega.
        assert!(load(&dir, &document, (fingerprint.0, fingerprint.1 + 1), 0, 0).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn smaller_scale_does_not_replace_bigger() {
        let dir = temp_dir("scale");
        let document = dir.join("doc.pdf");
        std::fs::write(&document, b"%PDF-fake").unwrap();
        let fingerprint = crate::cache::file_fingerprint(&document).unwrap();
        assert!(save(&dir, &document, fingerprint, &raster(0, 1.0)));
        assert!(!save(&dir, &document, fingerprint, &raster(0, 0.5)));
        assert_eq!(load(&dir, &document, fingerprint, 0, 0).unwrap().scale, 1.0);
        // Outra página substitui: é a última mostrada.
        assert!(save(&dir, &document, fingerprint, &raster(3, 0.5)));
        assert!(load(&dir, &document, fingerprint, 0, 0).is_none());
        assert!(load(&dir, &document, fingerprint, 3, 0).is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
