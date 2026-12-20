/// Smoke test real das APIs de Poppler-glib usadas pelo BigPDFView (B60).
///
/// O stub anterior só imprimia afirmações fixas ("6 páginas", "A4") sem
/// abrir nada e sem nenhum assert — passava sempre, mesmo com o Poppler
/// quebrado. Este binário abre de verdade o fixture `tests/fixtures/small.pdf`,
/// confere o número de páginas, renderiza a primeira página em Cairo e
/// valida o modelo de concorrência do aplicativo (uma thread dona
/// dos documentos, como o serviço Poppler único da Fase 3).
///
/// Falha com código de saída diferente de zero em qualquer problema, e é
/// executado pela suíte de testes via `tests/test_poppler_smoke.rs`.
use anyhow::{anyhow, ensure, Context, Result};
use cairo::{Context as CairoContext, Format, ImageSurface};
use std::path::PathBuf;
use std::sync::mpsc;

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

    // 3. Concorrência: pedidos de várias threads, um documento só na
    // thread dona. É o modelo do aplicativo (serviço Poppler único):
    // quem pede manda o pedido e espera a resposta; só a thread dona
    // encosta no Poppler.
    let (request_tx, request_rx) = mpsc::channel::<mpsc::Sender<Result<usize>>>();
    let owner_uri = uri.clone();
    let owner = std::thread::Builder::new()
        .name("test_poppler-owner".into())
        .spawn(move || -> Result<()> {
            let document = poppler::Document::from_file(&owner_uri, None)
                .map_err(|error| anyhow!("thread dona: {error}"))?;
            ensure!(
                document.n_pages() == 6,
                "thread dona: contagem de páginas errada"
            );
            while let Ok(reply) = request_rx.recv() {
                let _ = reply.send(render_first_page(&document).map(|(_, _, n)| n));
            }
            Ok(())
        })
        .context("não foi possível iniciar a thread dona")?;
    let mut handles = Vec::new();
    for thread_index in 0..4 {
        let request_tx = request_tx.clone();
        handles.push(
            std::thread::Builder::new()
                .name(format!("test_poppler-{thread_index}"))
                .spawn(move || -> Result<()> {
                    let (reply_tx, reply_rx) = mpsc::channel();
                    request_tx
                        .send(reply_tx)
                        .map_err(|_| anyhow!("thread dona não respondeu"))?;
                    let non_white = reply_rx
                        .recv()
                        .map_err(|_| anyhow!("thread dona não respondeu"))??;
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
    drop(request_tx);
    owner
        .join()
        .map_err(|_| anyhow!("thread dona terminou com pânico"))??;
    println!("OK: 4 threads pediram render à thread dona do documento");

    println!("test_poppler: tudo certo.");
    Ok(())
}
