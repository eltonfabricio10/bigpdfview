/// Smoke test real das APIs de Poppler-glib usadas pelo gpdfview (B60).
///
/// O stub anterior só imprimia afirmações fixas ("6 páginas", "A4") sem
/// abrir nada e sem nenhum assert — passava sempre, mesmo com o Poppler
/// quebrado. Este binário abre de verdade o fixture `tests/fixtures/small.pdf`,
/// confere o número de páginas, renderiza a primeira página em Cairo e
/// valida o modelo de concorrência do aplicativo (um `Document` por
/// thread, todos atrás de um único lock global, como `poppler_lock`).
///
/// Falha com código de saída diferente de zero em qualquer problema, e é
/// executado pela suíte de testes via `tests/test_poppler_smoke.rs`.
use anyhow::{anyhow, ensure, Context, Result};
use cairo::{Context as CairoContext, Format, ImageSurface};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

fn fixture_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("small.pdf")
}

fn fixture_uri() -> Result<String> {
    let path = fixture_path();
    let canonical = path
        .canonicalize()
        .with_context(|| format!("Fixture não encontrado: {}", path.display()))?;
    Ok(format!("file://{}", canonical.to_string_lossy()))
}

fn render_first_page(document: &poppler::Document) -> Result<(i32, i32, usize)> {
    let page = document
        .page(0)
        .ok_or_else(|| anyhow!("small.pdf não tem página 0"))?;
    let (width_points, height_points) = page.size();
    ensure!(
        width_points > 0.0 && height_points > 0.0,
        "tamanho de página inválido: {width_points}x{height_points} pt"
    );
    let width = width_points.ceil() as i32;
    let height = height_points.ceil() as i32;
    let mut surface = ImageSurface::create(Format::ARgb32, width, height)
        .context("não foi possível criar a superfície Cairo")?;
    let context = CairoContext::new(&surface).context("não foi possível criar o contexto Cairo")?;
    page.render(&context);
    surface.flush();
    drop(context);
    let non_white = surface
        .data()
        .map_err(|error| anyhow!("não foi possível ler os pixels renderizados: {error}"))?
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|pixel| pixel != &&[0xff, 0xff, 0xff, 0xff])
        .count();
    Ok((width, height, non_white))
}

fn main() -> Result<()> {
    let uri = fixture_uri()?;

    // 1. Abertura e informações do documento.
    let document = poppler::Document::from_file(&uri, None)
        .map_err(|error| anyhow!("não foi possível abrir small.pdf: {error}"))?;
    let page_count = document.n_pages();
    ensure!(
        page_count == 6,
        "small.pdf deveria ter 6 páginas, tem {page_count}"
    );
    println!("OK: small.pdf aberto, {page_count} páginas");

    // 2. Renderização da primeira página.
    let (width, height, non_white) = render_first_page(&document)?;
    ensure!(
        non_white > 100,
        "a página 0 renderizou quase em branco ({non_white} pixels não brancos)"
    );
    println!("OK: página 0 renderizada em {width}x{height}, {non_white} pixels não brancos");

    // 3. Concorrência: um Document por thread, atrás de um lock global.
    // É o modelo que o aplicativo usa (um worker de render + `poppler_lock`):
    // documentos distintos podem viver em threads distintas, mas todo
    // acesso ao Poppler passa pelo mesmo lock.
    let lock = Arc::new(Mutex::new(()));
    let mut handles = Vec::new();
    for thread_index in 0..4 {
        let uri = uri.clone();
        let lock = Arc::clone(&lock);
        handles.push(
            std::thread::Builder::new()
                .name(format!("test_poppler-{thread_index}"))
                .spawn(move || -> Result<()> {
                    let _guard = lock
                        .lock()
                        .map_err(|_| anyhow!("lock do Poppler envenenado"))?;
                    let document = poppler::Document::from_file(&uri, None)
                        .map_err(|error| anyhow!("thread {thread_index}: {error}"))?;
                    ensure!(
                        document.n_pages() == 6,
                        "thread {thread_index}: contagem de páginas errada"
                    );
                    let (_, _, non_white) = render_first_page(&document)?;
                    ensure!(non_white > 100, "thread {thread_index}: página em branco");
                    Ok(())
                })
                .context("não foi possível iniciar a thread de teste")?,
        );
    }
    for (thread_index, handle) in handles.into_iter().enumerate() {
        handle
            .join()
            .map_err(|_| anyhow!("thread {thread_index} terminou com pânico"))??;
    }
    println!("OK: 4 threads abriram e renderizaram small.pdf atrás do lock global");

    println!("test_poppler: tudo certo.");
    Ok(())
}
