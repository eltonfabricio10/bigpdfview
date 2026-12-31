//! Testes do serviço Poppler único: prioridade, cancelamento,
//! fatias, cache de documentos, senha, pool de miniaturas e
//! não-regressão de parse.

use super::{validate_pdf_content, PopplerService};
use crate::engine::{OpenError, RenderResult};
use crate::service_jobs::{Job, JobKind};
use crate::service_queue::{Priority, Queue, ServiceEvent};
use cairo::{Context, PdfSurface};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

static NEXT_FIXTURE: AtomicU64 = AtomicU64::new(0);

struct PdfFixture(PathBuf);

impl PdfFixture {
    fn two_page() -> Self {
        Self::create(612.0, 792.0, &["First fixture page", "Second fixture page"])
    }

    fn large_page() -> Self {
        Self::create(10_000.0, 10_000.0, &["Large page"])
    }

    fn create(width: f64, height: f64, pages: &[&str]) -> Self {
        let id = NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "bigpdfview-service-test-{}-{id}.pdf",
            std::process::id()
        ));
        let surface = PdfSurface::new(width, height, &path).expect("create test PDF");
        for (index, text) in pages.iter().enumerate() {
            let context = Context::new(&surface).expect("create PDF context");
            context.move_to(40.0, 60.0);
            context.show_text(text).expect("draw page");
            if index + 1 < pages.len() {
                context.show_page().expect("finish page");
            }
        }
        surface.finish();
        Self(path)
    }

    fn invalid() -> Self {
        let id = NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "bigpdfview-service-test-{}-{id}.pdf",
            std::process::id()
        ));
        fs::write(&path, b"not a PDF").expect("create invalid PDF fixture");
        Self(path)
    }
}

impl Drop for PdfFixture {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn service_with_owner(owner: u64) -> PopplerService {
    let service = PopplerService::new().expect("start service");
    service.register_owner(owner, None);
    service
}

fn wait_event(service: &PopplerService, owner: u64) -> ServiceEvent {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        match service.try_recv(owner) {
            Ok(event) => return event,
            Err(mpsc::TryRecvError::Empty) => {
                assert!(Instant::now() < deadline, "timeout waiting for event");
                thread::sleep(Duration::from_millis(2));
            }
            Err(error) => panic!("event channel closed: {error}"),
        }
    }
}

fn wait_page(service: &PopplerService, owner: u64) -> crate::engine::RenderedPage {
    loop {
        match wait_event(service, owner) {
            ServiceEvent::Render(RenderResult::Page(page)) => return page,
            ServiceEvent::Render(RenderResult::Error(error)) => {
                panic!("render failed: {}", error.message)
            }
            _ => {}
        }
    }
}

#[test]
fn validate_pdf_content_accepts_a_valid_pdf() {
    let path = PathBuf::from("tests/fixtures/small.pdf");
    assert!(validate_pdf_content(&path).is_ok());
}

#[test]
fn validate_pdf_content_rejects_a_corrupt_file() {
    let directory =
        std::env::temp_dir().join(format!("bigpdfview-validate-{}", std::process::id()));
    let _ = fs::create_dir_all(&directory);
    let path = directory.join("fake.pdf");
    fs::write(&path, b"not a pdf at all").expect("write fake pdf");
    let error = validate_pdf_content(&path).expect_err("corrupt file accepted");
    assert!(error.contains("not a valid PDF"), "unexpected: {error}");
    let _ = fs::remove_dir_all(&directory);
}

fn decode_base64(input: &str) -> Vec<u8> {
    fn value(byte: u8) -> Option<u8> {
        match byte {
            b'A'..=b'Z' => Some(byte - b'A'),
            b'a'..=b'z' => Some(byte - b'a' + 26),
            b'0'..=b'9' => Some(byte - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let mut out = Vec::new();
    let mut acc: u32 = 0;
    let mut nbits = 0;
    for &byte in input.as_bytes() {
        if byte == b'=' {
            break;
        }
        let Some(v) = value(byte) else { continue };
        acc = (acc << 6) | u32::from(v);
        nbits += 6;
        if nbits >= 8 {
            nbits -= 8;
            out.push((acc >> nbits) as u8);
        }
    }
    out
}

#[test]
fn password_path_needs_wrong_and_right_password() {
    // O caminho interno da senha (a tela é da frente seguinte):
    // sem senha pede senha, senha errada é erro claro em
    // português, senha certa abre e a página renderiza. A senha
    // fica só na memória do serviço. Cache global de 2 documentos:
    // teste paralelo pode despejar este entre abrir e renderizar;
    // repete com cópia nova até uma rodada sem despejo.
    let encoded = fs::read_to_string("tests/fixtures/encrypted.pdf.b64").expect("read b64 fixture");
    let bytes = decode_base64(&encoded);
    for _attempt in 0..12 {
        let id = NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed);
        let directory = std::env::temp_dir().join(format!(
            "bigpdfview-service-encrypted-{}-{id}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&directory);
        let path = directory.join("encrypted.pdf");
        fs::write(&path, &bytes).expect("write decoded fixture");

        let error = validate_pdf_content(&path).expect_err("encrypted accepted");
        assert!(error.contains("password-protected"), "unexpected: {error}");

        let service = service_with_owner(1);
        assert_eq!(
            service.open_and_validate(&path, None),
            Err(OpenError::NeedsPassword)
        );
        assert_eq!(
            service.open_and_validate(&path, Some("errada")),
            Err(OpenError::WrongPassword)
        );
        let page_count = service
            .open_and_validate(&path, Some("senha123"))
            .expect("right password opens");
        assert!(page_count > 0);
        service.request(1, path.clone(), 0, 0.5, 1.0, 0);
        let mut rendered = None;
        let mut evicted = false;
        while rendered.is_none() && !evicted {
            match wait_event(&service, 1) {
                ServiceEvent::Render(RenderResult::Page(page)) => rendered = Some(page),
                ServiceEvent::Render(RenderResult::Error(error)) => {
                    assert!(
                        error.message.contains("password-protected"),
                        "render failed: {}",
                        error.message
                    );
                    evicted = true;
                }
                _ => {}
            }
        }
        service.shutdown();
        let _ = fs::remove_dir_all(&directory);
        if let Some(page) = rendered {
            assert_eq!(page.page_count, page_count);
            return;
        }
        std::thread::sleep(Duration::from_millis(60));
    }
    panic!("documento despejado do cache em todas as tentativas");
}

#[test]
fn outline_resolves_named_destinations_to_the_right_pages() {
    let service = service_with_owner(1);
    let receiver = service.outline(
        1,
        1,
        PathBuf::from("tests/fixtures/large-long.pdf"),
        std::sync::Arc::new(|| {}),
    );
    let entries = receiver
        .recv_timeout(Duration::from_secs(15))
        .expect("outline reply")
        .expect("outline");
    assert!(!entries.entries.is_empty());
    assert!(!entries.truncated);
    let page_of = |title: &str| {
        entries
            .entries
            .iter()
            .find(|entry| entry.title == title)
            .and_then(|entry| entry.page_index)
            .map(|page_index| page_index + 1)
    };
    assert_eq!(page_of("Introduction"), Some(7));
    assert_eq!(page_of("News"), Some(11));
    assert_eq!(page_of("Ghostscript Release Dates"), Some(13));
    service.shutdown();
}

#[test]
fn outline_keeps_headings_without_a_valid_page() {
    // PDF montado à mão: destino válido, destino fora do
    // intervalo, URI com filho válido e destino nomeado
    // ausente. Nada some nem vira "página 1" falsa: sem página
    // válida, a entrada fica como título não clicável e o
    // filho continua indentado sob o pai.
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R /Outlines 3 0 R >>",
        "<< /Type /Pages /Kids [4 0 R 5 0 R 6 0 R] /Count 3 >>",
        "<< /Type /Outlines /First 7 0 R /Last 11 0 R /Count 5 >>",
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>",
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>",
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>",
        "<< /Title (Valid) /Parent 3 0 R /Next 8 0 R /Dest [5 0 R /XYZ 0 792 0] >>",
        "<< /Title (Out of range) /Parent 3 0 R /Prev 7 0 R /Next 9 0 R /Dest [999 /XYZ 0 792 0] >>",
        "<< /Title (External) /Parent 3 0 R /Prev 8 0 R /Next 11 0 R /First 10 0 R /Last 10 0 R /Count 1 /A << /S /URI /URI (https://example.invalid) >> >>",
        "<< /Title (Child) /Parent 9 0 R /Dest [6 0 R /Fit] >>",
        "<< /Title (Missing named) /Parent 3 0 R /Prev 9 0 R /Dest (missing) >>",
    ];
    let mut pdf = String::from("%PDF-1.7\n");
    let mut offsets = Vec::new();
    for (index, object) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.push_str(&format!("{} 0 obj\n{object}\nendobj\n", index + 1));
    }
    let xref = pdf.len();
    pdf.push_str(&format!("xref\n0 {}\n", objects.len() + 1));
    pdf.push_str("0000000000 65535 f \n");
    for offset in offsets {
        pdf.push_str(&format!("{offset:010} 00000 n \n"));
    }
    pdf.push_str(&format!(
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
        objects.len() + 1
    ));
    let id = NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "bigpdfview-outline-test-{}-{id}.pdf",
        std::process::id()
    ));
    fs::write(&path, pdf).expect("write outline fixture");

    let service = service_with_owner(1);
    let receiver = service.outline(1, 1, path.clone(), std::sync::Arc::new(|| {}));
    let outline = receiver
        .recv_timeout(Duration::from_secs(15))
        .expect("outline reply")
        .expect("outline");
    service.shutdown();
    let _ = fs::remove_file(&path);

    assert!(!outline.truncated);
    let seen: Vec<(&str, Option<i32>, u32)> = outline
        .entries
        .iter()
        .map(|entry| (entry.title.as_str(), entry.page_index, entry.depth))
        .collect();
    assert_eq!(
        seen,
        vec![
            ("Valid", Some(1), 0),
            ("Out of range", None, 0),
            ("External", None, 0),
            ("Child", Some(2), 1),
            ("Missing named", None, 0),
        ]
    );
}

#[test]
fn loads_and_renders_a_pdf_page() {
    let fixture = PdfFixture::two_page();
    let service = service_with_owner(1);
    let generation = service.request(1, fixture.0.clone(), 0, 0.5, 1.0, 0);
    let page = wait_page(&service, 1);
    assert_eq!(page.generation, generation);
    assert_eq!(page.page_index, 0);
    assert_eq!(page.page_count, 2);
    assert_eq!(page.width, 306);
    assert_eq!(page.height, 396);
    assert_eq!(page.pixels.len(), (page.stride * page.height) as usize);
    service.shutdown();
}

#[test]
fn clamps_saved_page_to_replaced_document_length() {
    let fixture = PdfFixture::two_page();
    let service = service_with_owner(1);
    let generation = service.request(1, fixture.0.clone(), 99, 1.0, 1.0, 0);
    let page = wait_page(&service, 1);
    assert_eq!(page.generation, generation);
    assert_eq!(page.page_index, 1);
    service.shutdown();
}

#[test]
fn prefetches_an_adjacent_page() {
    let fixture = PdfFixture::two_page();
    let service = service_with_owner(1);
    let generation = service.request(1, fixture.0.clone(), 0, 0.5, 1.0, 0);
    let _ = wait_page(&service, 1);
    service.prefetch(
        &super::PrefetchRequest {
            owner: 1,
            path: fixture.0.clone(),
            zoom: 0.5,
            device_scale: 1.0,
            generation,
            rotation: 0,
            visible_companion: false,
        },
        &[1],
    );
    let page = wait_page(&service, 1);
    assert!(page.prefetch);
    assert_eq!(page.generation, generation);
    assert_eq!(page.page_index, 1);
    service.shutdown();
}

#[test]
fn coalesces_rapid_navigation_to_the_latest_page_request() {
    let fixture = PdfFixture::two_page();
    let service = service_with_owner(1);
    service.request(1, fixture.0.clone(), 0, 0.5, 1.0, 0);
    service.request(1, fixture.0.clone(), 1, 0.5, 1.0, 0);
    let latest = service.request(1, fixture.0.clone(), 0, 0.5, 1.0, 0);
    loop {
        let page = wait_page(&service, 1);
        if page.generation == latest {
            assert_eq!(page.page_index, 0);
            break;
        }
    }
    service.shutdown();
}

#[test]
fn auto_scales_a_page_that_exceeds_the_render_memory_limit() {
    let fixture = PdfFixture::large_page();
    let service = service_with_owner(1);
    service.request(1, fixture.0.clone(), 0, 4.0, 1.0, 0);
    let page = wait_page(&service, 1);
    assert!(page.scale < 4.0);
    assert!(page.width > 0 && page.height > 0);
    assert!((page.stride as usize) * (page.height as usize) <= 64 * 1024 * 1024);
    service.shutdown();
}

#[test]
fn responses_are_routed_only_to_the_owning_tab() {
    let fixture = PdfFixture::two_page();
    let service = PopplerService::new().expect("service");
    service.register_owner(1, None);
    service.register_owner(2, None);
    service.request(1, fixture.0.clone(), 0, 0.5, 1.0, 0);
    service.request(2, fixture.0.clone(), 1, 0.5, 1.0, 0);
    assert_eq!(wait_page(&service, 1).page_index, 0);
    assert_eq!(wait_page(&service, 2).page_index, 1);
    // Fechar uma aba não mata a outra nem o serviço.
    service.unregister_owner(1);
    service.request(2, fixture.0.clone(), 0, 0.5, 1.0, 0);
    assert_eq!(wait_page(&service, 2).page_index, 0);
    assert!(service.worker_alive());
    service.shutdown();
}

#[test]
fn reload_document_reopens_a_changed_file() {
    let fixture = PdfFixture::two_page();
    let service = service_with_owner(1);
    service.request(1, fixture.0.clone(), 0, 0.5, 1.0, 0);
    assert_eq!(wait_page(&service, 1).page_count, 2);
    // Regenera o arquivo com 1 página e avisa o serviço.
    let replacement = PdfFixture::create(612.0, 792.0, &["Only page"]);
    fs::copy(&replacement.0, &fixture.0).expect("replace fixture");
    service.reload_document(&fixture.0);
    service.request(1, fixture.0.clone(), 0, 0.5, 1.0, 0);
    assert_eq!(wait_page(&service, 1).page_count, 1);
    service.shutdown();
}

#[test]
fn invalid_pdf_is_a_render_error_not_a_crash() {
    let fixture = PdfFixture::invalid();
    let service = service_with_owner(1);
    let generation = service.request(1, fixture.0.clone(), 0, 1.0, 1.0, 0);
    match wait_event(&service, 1) {
        ServiceEvent::Render(RenderResult::Error(error)) => {
            assert_eq!(error.generation, generation);
            assert!(!error.message.is_empty());
        }
        other => panic!("expected render error, got {other:?}"),
    }
    service.shutdown();
}

#[test]
fn search_finds_matches_and_reports_progress_in_slices() {
    let service = service_with_owner(1);
    service.search(
        1,
        7,
        PathBuf::from("tests/fixtures/large-long.pdf"),
        "Ghostscript".to_string(),
        poppler::FindFlags::empty(),
        0,
    );
    let mut progress_events = 0;
    loop {
        match wait_event(&service, 1) {
            ServiceEvent::SearchProgress { generation, .. } => {
                assert_eq!(generation, 7);
                progress_events += 1;
            }
            ServiceEvent::SearchDone { result, .. } => {
                let result = result.expect("search");
                assert!(!result.matches.is_empty());
                break;
            }
            _ => {}
        }
    }
    assert!(progress_events >= 2, "busca fatiada reporta progresso");
    service.shutdown();
}

#[test]
fn visible_page_jumps_ahead_of_a_long_search() {
    // A meta da fase: virar a página durante busca longa não
    // espera a busca terminar (fatias cedem a fila).
    let service = service_with_owner(1);
    let path = PathBuf::from("tests/fixtures/large-long.pdf");
    service.search(
        1,
        3,
        path.clone(),
        "zzzzqqxx".to_string(),
        poppler::FindFlags::empty(),
        0,
    );
    service.request(1, path, 100, 1.0, 1.0, 0);
    loop {
        match wait_event(&service, 1) {
            ServiceEvent::Render(RenderResult::Page(page)) => {
                assert_eq!(page.page_index, 100);
                break;
            }
            ServiceEvent::SearchDone { .. } => {
                panic!("a busca terminou antes da página: prioridade falhou")
            }
            _ => {}
        }
    }
    service.cancel_search(1);
    service.shutdown();
}

#[test]
fn cancelling_search_and_closing_owner_do_not_affect_others() {
    let service = PopplerService::new().expect("service");
    service.register_owner(1, None);
    service.register_owner(2, None);
    let path = PathBuf::from("tests/fixtures/large-long.pdf");
    service.search(
        1,
        1,
        path.clone(),
        "zzzzqqxx".to_string(),
        poppler::FindFlags::empty(),
        0,
    );
    service.cancel_search(1);
    service.unregister_owner(1);
    let fixture = PdfFixture::two_page();
    service.request(2, fixture.0.clone(), 1, 0.5, 1.0, 0);
    assert_eq!(wait_page(&service, 2).page_index, 1);
    assert!(service.try_recv(1).is_err(), "dono fechado não recebe");
    service.shutdown();
}

#[test]
fn thumbnail_stale_generation_is_cancelled_in_the_queue() {
    let service = service_with_owner(9);
    let path = PathBuf::from("tests/fixtures/large-long.pdf");
    let wake: crate::ui_dispatch::WakeFn = std::sync::Arc::new(|| {});
    let mut receivers = Vec::new();
    for page in 0..24 {
        receivers.push(service.thumbnail(9, 1, path.clone(), page, 0, 184, wake.clone(), false));
    }
    // Barra refeita: geração nova cancela as miniaturas velhas
    // ainda na fila (resposta cancelada, sem renderizar).
    let fresh = service.thumbnail(9, 2, path, 0, 0, 184, wake, false);
    let mut cancelled = 0;
    for receiver in receivers {
        match receiver.recv_timeout(Duration::from_secs(15)) {
            // Geração velha volta cancelada tipada, nunca como
            // erro da página: a barra não queima tentativa com isso.
            Ok(Err(crate::engine::ThumbnailError::Cancelled)) => cancelled += 1,
            Ok(Ok(_)) => {}
            other => panic!("miniatura velha respondeu estranho: {other:?}"),
        }
    }
    assert!(cancelled > 0, "miniaturas de geração velha canceladas");
    let image = fresh
        .recv_timeout(Duration::from_secs(15))
        .expect("fresh thumbnail reply")
        .expect("fresh thumbnail");
    assert!(image.width > 0 && image.height > 0);
    assert!(image.width.max(image.height) <= 184);
    service.shutdown();
}

#[test]
fn thumbnail_pool_renders_many_pages_correctly() {
    // 30 miniaturas de uma vez (abaixo do teto de 32 por dono):
    // o pool renderiza em paralelo e todas voltam certas, sem
    // passar pela fila da página principal.
    let service = service_with_owner(11);
    let path = PathBuf::from("tests/fixtures/large-long.pdf");
    let wake: crate::ui_dispatch::WakeFn = std::sync::Arc::new(|| {});
    let receivers: Vec<_> = (0..30)
        .map(|page| service.thumbnail(11, 1, path.clone(), page, 0, 184, wake.clone(), false))
        .collect();
    for receiver in receivers {
        let image = receiver
            .recv_timeout(Duration::from_secs(15))
            .expect("thumbnail reply")
            .expect("thumbnail");
        assert!(image.width > 0 && image.height > 0);
        assert!(image.width.max(image.height) <= 184);
        assert!(!image.pixels.is_empty());
    }
    service.shutdown();
}

#[test]
fn thumbnail_pool_opens_protected_document_and_forget_locks_it() {
    // Documento protegido aberto com senha: a miniatura sai pelo
    // pool (cópia própria, senha compartilhada). Depois do
    // forget_document, fechar é trancar também no pool: a
    // miniatura seguinte não abre sem a senha de novo.
    let encoded = fs::read_to_string("tests/fixtures/encrypted.pdf.b64").expect("read b64 fixture");
    let bytes = decode_base64(&encoded);
    let id = NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed);
    let directory = std::env::temp_dir().join(format!(
        "bigpdfview-service-encrypted-thumb-{}-{id}",
        std::process::id()
    ));
    let _ = fs::create_dir_all(&directory);
    let path = directory.join("encrypted.pdf");
    fs::write(&path, &bytes).expect("write decoded fixture");

    let service = service_with_owner(12);
    service
        .open_and_validate(&path, Some("senha123"))
        .expect("right password opens");
    let wake: crate::ui_dispatch::WakeFn = std::sync::Arc::new(|| {});
    let image = service
        .thumbnail(12, 1, path.clone(), 0, 0, 184, wake.clone(), false)
        .recv_timeout(Duration::from_secs(15))
        .expect("thumbnail reply")
        .expect("miniatura de documento protegido pelo pool");
    assert!(image.width > 0 && image.height > 0);

    service.forget_document(path.clone());
    let locked = service
        .thumbnail(12, 2, path.clone(), 0, 0, 184, wake, false)
        .recv_timeout(Duration::from_secs(15))
        .expect("thumbnail reply after forget");
    assert!(
        locked.is_err(),
        "depois do forget, o pool não abre sem senha"
    );
    service.shutdown();
    let _ = fs::remove_dir_all(&directory);
}

/// Medição do pool: miniaturas de PDF escaneado em paralelo.
/// Rodar com: cargo test --release bench_pool -- --ignored --nocapture
/// (precisa do fixture /tmp/scan.pdf, imagem 2480x3508 por página).
#[test]
#[ignore = "benchmark manual do pool de miniaturas"]
fn bench_pool_miniaturas_escaneadas() {
    let path = PathBuf::from("/tmp/scan.pdf");
    if !path.exists() {
        println!("BENCH pool: /tmp/scan.pdf não existe, pulando");
        return;
    }
    let service = service_with_owner(13);
    let wake: crate::ui_dispatch::WakeFn = std::sync::Arc::new(|| {});
    let t = Instant::now();
    let receivers: Vec<_> = (0..30)
        .map(|page| service.thumbnail(13, 1, path.clone(), page, 0, 184, wake.clone(), false))
        .collect();
    for receiver in receivers {
        let _ = receiver
            .recv_timeout(Duration::from_secs(30))
            .expect("thumbnail reply")
            .expect("thumbnail");
    }
    println!(
        "BENCH pool miniaturas30_escaneadas_total={:.1}ms",
        t.elapsed().as_secs_f64() * 1000.0
    );
    service.shutdown();
}

#[test]
fn metadata_and_navigation_do_not_reparse_the_document() {
    // Validação fundida + metadados cacheados: abrir, renderizar,
    // tamanhos, sumário e propriedades = uma parse só. O cache de
    // documentos é global (2 documentos) e outros testes em
    // paralelo podem despejar este; tenta com cópias novas até
    // uma rodada sem despejo provar o mecanismo.
    for _attempt in 0..12 {
        let id = NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "bigpdfview-service-noreparse-{}-{id}.pdf",
            std::process::id()
        ));
        fs::copy("tests/fixtures/medium.pdf", &path).expect("copy fixture");
        let service = service_with_owner(5);
        let opens_before = service.opens_for_path(&path);
        service.open_and_validate(&path, None).expect("open");
        service.request(5, path.clone(), 0, 0.5, 1.0, 0);
        let _ = wait_page(&service, 5);
        service.page_sizes(5, path.clone());
        loop {
            if let ServiceEvent::PageSizes { sizes, .. } = wait_event(&service, 5) {
                assert!(!sizes.is_empty());
                break;
            }
        }
        let wake: crate::ui_dispatch::WakeFn = std::sync::Arc::new(|| {});
        let _ = service
            .outline(5, 1, path.clone(), wake.clone())
            .recv_timeout(Duration::from_secs(15))
            .expect("outline reply");
        let properties = service
            .properties(5, 1, path.clone(), wake)
            .recv_timeout(Duration::from_secs(15))
            .expect("properties reply")
            .expect("properties");
        assert!(properties.iter().any(|(name, _)| name == "Pages"));
        let opens = service.opens_for_path(&path) - opens_before;
        service.shutdown();
        let _ = fs::remove_file(&path);
        if opens == 1 {
            return;
        }
        // Espera a janela de despejo dos testes paralelos passar.
        std::thread::sleep(Duration::from_millis(60));
    }
    panic!("documento reparseado em todas as tentativas");
}

#[test]
fn document_cache_is_bounded_and_reopens_evicted() {
    // Cache de 2 documentos: abrir A, B, C despeja o menos usado;
    // voltar a ele reabre (parse nova) e continua funcionando.
    let a = PdfFixture::two_page();
    let b = PdfFixture::two_page();
    let c = PdfFixture::two_page();
    let service = service_with_owner(1);
    for fixture in [&a, &b, &c, &a] {
        service
            .open_and_validate(&fixture.0, None)
            .expect("open document");
    }
    assert!(
        service.opens_for_path(&a.0) >= 2,
        "documento despejado do cache reabriu"
    );
    service.request(1, a.0.clone(), 0, 0.5, 1.0, 0);
    assert_eq!(wait_page(&service, 1).page_count, 2);
    service.shutdown();
}

#[test]
fn panic_in_a_job_does_not_kill_the_service() {
    let service = service_with_owner(1);
    let receiver = service.panic_for_test();
    assert!(receiver
        .recv_timeout(Duration::from_secs(15))
        .expect("panic reply")
        .is_err());
    assert!(service.worker_alive(), "serviço sobrevive ao pânico");
    let fixture = PdfFixture::two_page();
    service.request(1, fixture.0.clone(), 0, 0.5, 1.0, 0);
    assert_eq!(wait_page(&service, 1).page_index, 0);
    service.shutdown();
}

#[test]
fn queue_orders_by_priority_then_age() {
    let mut queue = Queue::default();
    let (tx, _rx) = mpsc::channel();
    let job = |priority| {
        Job::blocking(
            priority,
            JobKind::Inspect {
                path: PathBuf::from("/tmp/x.pdf"),
                reply: tx.clone(),
            },
        )
    };
    queue.push(job(Priority::Search));
    queue.push(job(Priority::Thumbnail));
    queue.push(job(Priority::Visible));
    queue.push(job(Priority::Companion));
    queue.push(job(Priority::Metadata));
    let order: Vec<Priority> = (0..5)
        .map(|_| queue.pop_next().expect("job").priority)
        .collect();
    assert_eq!(
        order,
        vec![
            Priority::Visible,
            Priority::Companion,
            Priority::Thumbnail,
            Priority::Metadata,
            Priority::Search
        ]
    );
}

#[test]
fn queue_aging_promotes_starved_background_work() {
    let mut queue = Queue::default();
    let (tx, _rx) = mpsc::channel();
    let job = |priority| {
        Job::blocking(
            priority,
            JobKind::Inspect {
                path: PathBuf::from("/tmp/x.pdf"),
                reply: tx.clone(),
            },
        )
    };
    queue.push(job(Priority::Search));
    queue.push(job(Priority::Thumbnail));
    // Busca esperando há 10 s sobe para o nível da pré-busca e
    // passa na frente da miniatura recém-chegada.
    queue.jobs[0].enqueued_at = Instant::now() - Duration::from_secs(10);
    assert_eq!(queue.pop_next().expect("job").priority, Priority::Search);
}

/// Medição Fase 3 (antes/depois): documento de 477 páginas.
/// Rodar com: cargo test --release bench_fase3 -- --ignored --nocapture
#[test]
#[ignore = "benchmark manual da Fase 3"]
fn bench_fase3_documento_grande() {
    let path = PathBuf::from("tests/fixtures/large-long.pdf");
    let rss = || {
        fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|s| {
                s.lines()
                    .find(|l| l.starts_with("VmRSS"))
                    .map(str::to_string)
            })
            .unwrap_or_default()
    };
    let service = service_with_owner(1);
    // 1. Abertura: validação fundida + primeira página (uma parse).
    let t = Instant::now();
    service.open_and_validate(&path, None).expect("open");
    let validate_ms = t.elapsed().as_secs_f64() * 1000.0;
    service.request(1, path.clone(), 0, 1.0, 1.0, 0);
    let page = wait_page(&service, 1);
    println!(
        "BENCH abertura validacao={validate_ms:.1}ms total_ate_pagina1={:.1}ms paginas={} {}",
        t.elapsed().as_secs_f64() * 1000.0,
        page.page_count,
        rss()
    );
    // 2. Metadados (cacheados no documento aberto).
    let wake: crate::ui_dispatch::WakeFn = std::sync::Arc::new(|| {});
    for name in ["tamanhos", "sumario", "propriedades"] {
        let t = Instant::now();
        match name {
            "tamanhos" => {
                service.page_sizes(1, path.clone());
                loop {
                    if let ServiceEvent::PageSizes { .. } = wait_event(&service, 1) {
                        break;
                    }
                }
            }
            "sumario" => {
                let _ = service
                    .outline(1, 1, path.clone(), wake.clone())
                    .recv_timeout(Duration::from_secs(30))
                    .expect("outline");
            }
            _ => {
                let _ = service
                    .properties(1, 1, path.clone(), wake.clone())
                    .recv_timeout(Duration::from_secs(30))
                    .expect("properties");
            }
        }
        println!(
            "BENCH metadado {name}={:.1}ms",
            t.elapsed().as_secs_f64() * 1000.0
        );
    }
    // 3. Virada de página durante busca longa (termo raro).
    let t_search = Instant::now();
    service.search(
        1,
        1,
        path.clone(),
        "zzzzqqxx".to_string(),
        poppler::FindFlags::empty(),
        0,
    );
    thread::sleep(Duration::from_millis(30));
    let mut lat = Vec::new();
    for i in 0..5 {
        let t = Instant::now();
        service.request(1, path.clone(), 100 + i * 50, 1.0, 1.0, 0);
        let _ = wait_page(&service, 1);
        lat.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    let found = loop {
        if let ServiceEvent::SearchDone { result, .. } = wait_event(&service, 1) {
            break result.expect("search").matches.len();
        }
    };
    println!(
        "BENCH busca_total={:.1}ms achados={found} viradas_durante_busca_ms={lat:?}",
        t_search.elapsed().as_secs_f64() * 1000.0
    );
    // 4. Miniaturas (60, em lotes de 12 como a barra visível) +
    // virada no meio do primeiro lote.
    let t = Instant::now();
    let mut turn_ms = 0.0;
    for batch in 0..5 {
        let mut receivers = Vec::new();
        for page in batch * 12..batch * 12 + 12 {
            receivers.push(service.thumbnail(
                1,
                1,
                path.clone(),
                page,
                0,
                184,
                wake.clone(),
                false,
            ));
        }
        if batch == 0 {
            thread::sleep(Duration::from_millis(30));
            let t_turn = Instant::now();
            service.request(1, path.clone(), 200, 1.0, 1.0, 0);
            let _ = wait_page(&service, 1);
            turn_ms = t_turn.elapsed().as_secs_f64() * 1000.0;
        }
        for receiver in receivers {
            let _ = receiver
                .recv_timeout(Duration::from_secs(30))
                .expect("thumbnail reply")
                .expect("thumbnail");
        }
    }
    println!(
        "BENCH miniaturas60_total={:.1}ms virada_durante_miniaturas={turn_ms:.1}ms {}",
        t.elapsed().as_secs_f64() * 1000.0,
        rss()
    );
    service.shutdown();
}

#[test]
fn shutdown_of_one_handle_cancels_only_its_own_work() {
    let first = service_with_owner(1);
    let second = service_with_owner(1);
    let path = PathBuf::from("tests/fixtures/large-long.pdf");
    first.search(
        1,
        1,
        path.clone(),
        "zzzzqqxx".to_string(),
        poppler::FindFlags::empty(),
        0,
    );
    first.shutdown();
    assert!(first.try_recv(1).is_err());
    second.request(1, path, 3, 0.5, 1.0, 0);
    assert_eq!(wait_page(&second, 1).page_index, 3);
    second.shutdown();
}

#[test]
fn prefetch_and_thumbnail_queues_are_bounded_per_owner() {
    let service = service_with_owner(4);
    let path = PathBuf::from("tests/fixtures/large-long.pdf");
    service.prefetch(
        &super::PrefetchRequest {
            owner: 4,
            path: path.clone(),
            zoom: 1.0,
            device_scale: 1.0,
            generation: 1,
            rotation: 0,
            visible_companion: false,
        },
        &[0, 1, 2, 3, 4, 5, 6, 7],
    );
    let wake: crate::ui_dispatch::WakeFn = std::sync::Arc::new(|| {});
    let mut receivers = Vec::new();
    for page in 0..60 {
        receivers.push(service.thumbnail(4, 1, path.clone(), page, 0, 184, wake.clone(), false));
    }
    let key = service.owner_key(4);
    let prefetches = service
        .shared
        .lock_queue()
        .jobs
        .iter()
        .filter(|job| job.owner == Some(key) && job.priority == Priority::Prefetch)
        .count();
    // Miniaturas moram no pool, com o mesmo teto por dono.
    let thumbnails = service.shared.thumbnails.queued_for_owner(key);
    assert!(prefetches <= 4, "pré-busca na fila: {prefetches}");
    assert!(thumbnails <= 32, "miniaturas na fila: {thumbnails}");
    service.shutdown();
    for receiver in receivers {
        let _ = receiver.recv_timeout(Duration::from_secs(15));
    }
}

#[test]
fn rejects_empty_missing_and_non_pdf_paths_before_poppler() {
    let service = PopplerService::new().expect("service");
    for path in [
        PathBuf::from("/definitely/not/here.pdf"),
        PathBuf::from("tests/fixtures/small.pdf.txt"),
    ] {
        assert!(service.open_and_validate(&path, None).is_err());
    }
    let empty = PdfFixture::invalid();
    fs::write(&empty.0, b"").expect("empty fixture");
    assert!(service.open_and_validate(&empty.0, None).is_err());
}

// ---- Frente do uso diário: seleção/cópia, permissão, links,
// ---- página só-imagem, extrair, imagem e OCR com dublê.

fn raw_pdf(objects: &[Vec<u8>]) -> Vec<u8> {
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (index, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", index + 1).as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    out.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
    );
    for offset in offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    out
}

fn stream_object(data: &[u8], extra: &str) -> Vec<u8> {
    let mut object = format!("<< /Length {} {extra} >>\nstream\n", data.len()).into_bytes();
    object.extend_from_slice(data);
    object.extend_from_slice(b"\nendstream");
    object
}

/// PDF de 3 páginas com texto conhecido e links de todos os
/// tipos: externo permitido, interno, Launch, JavaScript e
/// file: (os três últimos nunca podem virar link clicável).
fn text_and_links_fixture() -> PdfFixture {
    let id = NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "bigpdfview-daily-links-{}-{id}.pdf",
        std::process::id()
    ));
    let annots = "/Annots [\
        << /Type /Annot /Subtype /Link /Rect [72 560 320 590] /Border [0 0 1] \
           /A << /S /URI /URI (https://example.org/bigpdfview-teste) >> >> \
        << /Type /Annot /Subtype /Link /Rect [72 520 320 550] /Border [0 0 1] \
           /Dest [5 0 R /XYZ 0 792 null] >> \
        << /Type /Annot /Subtype /Link /Rect [72 480 320 510] /Border [0 0 1] \
           /A << /S /Launch /F (programa-malicioso) >> >> \
        << /Type /Annot /Subtype /Link /Rect [72 440 320 470] /Border [0 0 1] \
           /A << /S /JavaScript /JS (app.alert\\('oi'\\)) >> >> \
        << /Type /Annot /Subtype /Link /Rect [72 400 320 430] /Border [0 0 1] \
           /A << /S /URI /URI (file:///etc/passwd) >> >> ]";
    let mut objects: Vec<Vec<u8>> = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R] /Count 3 >>".to_vec(),
    ];
    for index in 0..3 {
        let extra = if index == 0 { annots } else { "" };
        objects.push(
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
                 /Resources << /Font << /F1 6 0 R >> >> /Contents {} 0 R {extra} >>",
                7 + index
            )
            .into_bytes(),
        );
    }
    objects.push(
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
            .to_vec(),
    );
    for lines in [
        "Documento de teste conhecido",
        "Pagina dois do documento",
        "Pagina tres destino do link",
    ] {
        let content = format!(
            "BT /F1 20 Tf 72 720 Td ({lines}) Tj 0 -32 Td (Segunda linha conhecida aqui) Tj ET"
        );
        objects.push(stream_object(content.as_bytes(), ""));
    }
    fs::write(&path, raw_pdf(&objects)).expect("write links fixture");
    PdfFixture(path)
}

/// Página só-imagem (escaneada): imagem sem camada de texto.
fn scanned_fixture() -> PdfFixture {
    let id = NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "bigpdfview-daily-scanned-{}-{id}.pdf",
        std::process::id()
    ));
    // Imagem cinza 8x8 sem compressão (DeviceGray).
    let pixels = vec![200u8; 64];
    let objects: Vec<Vec<u8>> = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] \
          /Resources << /XObject << /Im1 4 0 R >> >> /Contents 5 0 R >>"
            .to_vec(),
        stream_object(
            &pixels,
            "/Type /XObject /Subtype /Image /Width 8 /Height 8 \
             /ColorSpace /DeviceGray /BitsPerComponent 8",
        ),
        stream_object(b"q 595 0 0 842 0 0 cm /Im1 Do Q", ""),
    ];
    fs::write(&path, raw_pdf(&objects)).expect("write scanned fixture");
    PdfFixture(path)
}

fn dummy_wake() -> crate::ui_dispatch::WakeFn {
    std::sync::Arc::new(|| {})
}

#[test]
fn daily_selection_copies_known_text_with_highlight_rects() {
    let fixture = text_and_links_fixture();
    let service = PopplerService::new().expect("start service");
    // Do início da primeira linha ao fim da segunda (pontos,
    // origem em cima): texto conhecido da fixture.
    let receiver = service.selected_text(
        1,
        fixture.0.clone(),
        0,
        (72.0, 72.0),
        (612.0, 104.0),
        false,
        dummy_wake(),
    );
    let result = receiver
        .recv_timeout(Duration::from_secs(15))
        .expect("selected text reply")
        .expect("selected text");
    match result {
        crate::page_ops::SelectedText::Text { text, rects } => {
            assert!(text.contains("Documento de teste conhecido"), "{text}");
            assert!(text.contains("Segunda linha conhecida aqui"), "{text}");
            assert_eq!(rects.len(), 2, "um destaque por linha: {rects:?}");
        }
        other => panic!("expected text, got {other:?}"),
    }
    // Trecho sem texto é vazio claro, não erro.
    let receiver = service.selected_text(
        1,
        fixture.0.clone(),
        0,
        (72.0, 400.0),
        (300.0, 420.0),
        false,
        dummy_wake(),
    );
    let result = receiver
        .recv_timeout(Duration::from_secs(15))
        .expect("empty reply")
        .expect("empty selection");
    assert_eq!(result, crate::page_ops::SelectedText::Empty);
    // Página inteira ignora o retângulo e usa o tamanho real:
    // selecionar tudo do documento não corta página larga.
    let receiver = service.selected_text(
        1,
        fixture.0.clone(),
        0,
        (0.0, 0.0),
        (1.0, 1.0),
        true,
        dummy_wake(),
    );
    let result = receiver
        .recv_timeout(Duration::from_secs(15))
        .expect("whole page reply")
        .expect("whole page text");
    match result {
        crate::page_ops::SelectedText::Text { text, .. } => {
            assert!(text.contains("Documento de teste conhecido"), "{text}");
            assert!(text.contains("Segunda linha conhecida aqui"), "{text}");
        }
        other => panic!("expected text, got {other:?}"),
    }
    service.shutdown();
}

#[test]
fn daily_copy_permission_denied_never_returns_text() {
    // Fixture gerada com Ghostscript: abre sem senha, imprimir
    // pode, copiar não (pdfinfo: copy:no).
    let directory =
        std::env::temp_dir().join(format!("bigpdfview-daily-nocopy-{}", std::process::id()));
    let _ = fs::create_dir_all(&directory);
    let encoded =
        fs::read_to_string("tests/fixtures/copia-proibida.pdf.b64").expect("read b64 fixture");
    let path = directory.join("copia-proibida.pdf");
    fs::write(&path, decode_base64(&encoded)).expect("write decoded fixture");

    let service = PopplerService::new().expect("start service");
    let info = service
        .page_text_info(1, path.clone(), 0, dummy_wake())
        .recv_timeout(Duration::from_secs(15))
        .expect("info reply")
        .expect("page info");
    assert!(info.has_text);
    assert!(!info.copy_allowed, "cópia deveria estar proibida");
    let result = service
        .selected_text(
            1,
            path.clone(),
            0,
            (0.0, 0.0),
            (612.0, 792.0),
            false,
            dummy_wake(),
        )
        .recv_timeout(Duration::from_secs(15))
        .expect("selection reply")
        .expect("selection result");
    assert_eq!(result, crate::page_ops::SelectedText::CopyDenied);
    // Nem selecionando a página/documento inteiro.
    let result = service
        .selected_text(
            1,
            path.clone(),
            0,
            (0.0, 0.0),
            (1.0, 1.0),
            true,
            dummy_wake(),
        )
        .recv_timeout(Duration::from_secs(15))
        .expect("whole selection reply")
        .expect("whole selection result");
    assert_eq!(result, crate::page_ops::SelectedText::CopyDenied);
    service.shutdown();
    let _ = fs::remove_dir_all(&directory);
}

#[test]
fn daily_links_only_internal_and_allowed_external() {
    let fixture = text_and_links_fixture();
    let service = PopplerService::new().expect("start service");
    let info = service
        .page_text_info(1, fixture.0.clone(), 0, dummy_wake())
        .recv_timeout(Duration::from_secs(15))
        .expect("info reply")
        .expect("page info");
    assert!(info.has_text);
    assert!(info.copy_allowed);
    assert!(!info.needs_ocr, "página digital não oferece OCR");
    // Launch, JavaScript e file: foram descartados na leitura.
    assert_eq!(info.links.len(), 2, "links: {:?}", info.links);
    assert!(info.links.iter().any(|link| matches!(
        &link.target,
        crate::page_ops::LinkTarget::External(uri) if uri == "https://example.org/bigpdfview-teste"
    )));
    assert!(info
        .links
        .iter()
        .any(|link| link.target == crate::page_ops::LinkTarget::Internal(2)));
    service.shutdown();
}

#[test]
fn daily_scanned_page_is_detected_as_image_only() {
    let fixture = scanned_fixture();
    let service = PopplerService::new().expect("start service");
    let info = service
        .page_text_info(1, fixture.0.clone(), 0, dummy_wake())
        .recv_timeout(Duration::from_secs(15))
        .expect("info reply")
        .expect("page info");
    assert!(!info.has_text, "página só-imagem não tem texto");
    assert!(info.needs_ocr, "página só-imagem oferece OCR");
    service.shutdown();
}

/// Página mista: cabeçalho digital + corpo escaneado (imagem de
/// página inteira). Tem texto próprio, mas copiar traria só o
/// cabeçalho — tem que oferecer OCR.
fn mixed_fixture() -> PdfFixture {
    let id = NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "bigpdfview-daily-mixed-{}-{id}.pdf",
        std::process::id()
    ));
    let pixels = vec![200u8; 64];
    let objects: Vec<Vec<u8>> = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] \
          /Resources << /Font << /F1 6 0 R >> /XObject << /Im1 4 0 R >> >> \
          /Contents 5 0 R >>"
            .to_vec(),
        stream_object(
            &pixels,
            "/Type /XObject /Subtype /Image /Width 8 /Height 8 \
             /ColorSpace /DeviceGray /BitsPerComponent 8",
        ),
        stream_object(
            b"q 595 0 0 700 0 0 cm /Im1 Do Q \
              BT /F1 14 Tf 72 790 Td (Cabecalho digital pagina 1) Tj ET",
            "",
        ),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica \
           /Encoding /WinAnsiEncoding >>"
            .to_vec(),
    ];
    fs::write(&path, raw_pdf(&objects)).expect("write mixed fixture");
    PdfFixture(path)
}

#[test]
fn daily_mixed_page_offers_ocr_despite_header_text() {
    let fixture = mixed_fixture();
    let service = PopplerService::new().expect("start service");
    let info = service
        .page_text_info(1, fixture.0.clone(), 0, dummy_wake())
        .recv_timeout(Duration::from_secs(15))
        .expect("info reply")
        .expect("page info");
    assert!(info.has_text, "cabeçalho digital é texto próprio");
    assert!(
        info.needs_ocr,
        "página mista tem que oferecer OCR (corpo escaneado)"
    );
    service.shutdown();
}

#[test]
fn daily_copy_denied_blocks_page_image_and_extract() {
    // Respeitar sempre: cópia proibida bloqueia salvar imagem
    // (e OCR, que usa o mesmo render) e extrair páginas, com
    // aviso em português e sem gerar arquivo.
    let directory = std::env::temp_dir().join(format!(
        "bigpdfview-daily-nocopy-export-{}",
        std::process::id()
    ));
    let _ = fs::create_dir_all(&directory);
    let encoded =
        fs::read_to_string("tests/fixtures/copia-proibida.pdf.b64").expect("read b64 fixture");
    let path = directory.join("copia-proibida.pdf");
    fs::write(&path, decode_base64(&encoded)).expect("write decoded fixture");

    let service = PopplerService::new().expect("start service");
    let image_error = service
        .page_image(1, path.clone(), 0, 150.0 / 72.0, 0, dummy_wake())
        .recv_timeout(Duration::from_secs(15))
        .expect("image reply")
        .expect_err("imagem de cópia proibida tem que bloquear");
    assert!(
        image_error.contains("protected by its author"),
        "{image_error}"
    );
    service.shutdown();

    let destination = directory.join("extraida.pdf");
    let options = crate::printing::PrintOptions {
        page_range: Some((1, 1)),
        preserve_page_sizes: true,
        respect_copy_permission: true,
        overwrite_existing: true,
        ..crate::printing::PrintOptions::default()
    };
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let failure = crate::print_file::print_to_file(
        &path,
        &destination,
        &options,
        &cancel,
        Instant::now() + Duration::from_secs(60),
    )
    .expect_err("extrair cópia proibida tem que bloquear");
    assert_eq!(failure.kind, crate::printing::PrintErrorKind::CopyDenied);
    assert!(
        failure.message.contains("protected by its author"),
        "{}",
        failure.message
    );
    assert!(!destination.exists(), "nada é gerado ao bloquear");
    let _ = fs::remove_dir_all(&directory);
}

#[test]
fn password_is_forgotten_when_document_closes_and_file_changes() {
    // Fechar é trancar: esquecer o documento faz a reabertura
    // pedir a senha de novo. Arquivo trocado também não recebe a
    // senha velha. O cache de documentos é global (2 documentos)
    // e testes em paralelo podem despejar este entre uma abertura
    // e outra; repete com cópia nova até uma rodada sem despejo
    // provar o mecanismo (mesmo padrão do teste de metadados).
    let encoded = fs::read_to_string("tests/fixtures/encrypted.pdf.b64").expect("read b64 fixture");
    let bytes = decode_base64(&encoded);
    for _attempt in 0..12 {
        let id = NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed);
        let directory = std::env::temp_dir().join(format!(
            "bigpdfview-service-forget-{}-{id}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&directory);
        let path = directory.join("encrypted.pdf");
        fs::write(&path, &bytes).expect("write decoded fixture");

        let service = service_with_owner(1);
        service
            .open_and_validate(&path, Some("senha123"))
            .expect("right password opens");
        // Ainda aberto: revalidar sem senha usa a guardada. Se um
        // teste paralelo despejou o documento do cache global, a
        // rodada não prova nada: tenta outra cópia.
        if service.open_and_validate(&path, None) == Err(OpenError::NeedsPassword) {
            service.shutdown();
            let _ = fs::remove_dir_all(&directory);
            std::thread::sleep(Duration::from_millis(60));
            continue;
        }
        // Fechou a última aba: esquece documento e senha.
        service.forget_document(path.clone());
        assert_eq!(
            service.open_and_validate(&path, None),
            Err(OpenError::NeedsPassword),
            "reabrir depois de fechar pede a senha de novo"
        );
        // Abre de novo e o arquivo é trocado no disco (mesmo
        // conteúdo cifrado, tamanho diferente): a senha velha não
        // é tentada.
        service
            .open_and_validate(&path, Some("senha123"))
            .expect("right password opens again");
        let mut changed = bytes.clone();
        changed.push(b'\n');
        fs::write(&path, &changed).expect("replace file");
        assert_eq!(
            service.open_and_validate(&path, None),
            Err(OpenError::NeedsPassword),
            "arquivo trocado pede a senha nova, sem tentar a velha"
        );
        service.shutdown();
        let _ = fs::remove_dir_all(&directory);
        return;
    }
    panic!("documento despejado do cache em todas as tentativas");
}

#[test]
fn daily_page_image_has_exact_dimensions() {
    let fixture = text_and_links_fixture();
    let service = PopplerService::new().expect("start service");
    // 612x792 pt a 150 dpi (escala 150/72): 1275x1650 px.
    let image = service
        .page_image(1, fixture.0.clone(), 0, 150.0 / 72.0, 0, dummy_wake())
        .recv_timeout(Duration::from_secs(15))
        .expect("image reply")
        .expect("page image");
    assert_eq!((image.width, image.height), (1275, 1650));
    let png = crate::ocr::encode_png(image).expect("encode png");
    assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    service.shutdown();
}

#[test]
fn daily_extract_pages_keeps_count_content_and_original() {
    let fixture = text_and_links_fixture();
    let original = fs::read(&fixture.0).expect("read original");
    let directory =
        std::env::temp_dir().join(format!("bigpdfview-daily-extract-{}", std::process::id()));
    let _ = fs::create_dir_all(&directory);
    let destination = directory.join("extraidas.pdf");
    let options = crate::printing::PrintOptions {
        page_range: Some((2, 3)),
        orientation: crate::printing::PrintOrientation::Auto,
        scale: crate::printing::PrintScale::ActualSize,
        paper: crate::printing::PaperSize {
            name: std::borrow::Cow::Borrowed("Página"),
            media: std::borrow::Cow::Borrowed("Custom"),
            width_points: 612.0,
            height_points: 792.0,
        },
        ..crate::printing::PrintOptions::default()
    };
    let cancel = std::sync::atomic::AtomicBool::new(false);
    // Sobrescrever sem confirmar é recusado (nada silencioso).
    fs::write(&destination, b"ocupado").expect("occupy destination");
    let failure = crate::print_file::print_to_file(
        &fixture.0,
        &destination,
        &options,
        &cancel,
        Instant::now() + Duration::from_secs(60),
    )
    .expect_err("overwrite without confirmation");
    assert_eq!(
        failure.kind,
        crate::printing::PrintErrorKind::DestinationExists
    );
    assert_eq!(fs::read(&destination).unwrap(), b"ocupado");

    let mut confirmed = options.clone();
    confirmed.overwrite_existing = true;
    crate::print_file::print_to_file(
        &fixture.0,
        &destination,
        &confirmed,
        &cancel,
        Instant::now() + Duration::from_secs(60),
    )
    .expect("extract pages");
    // Original intacto, byte a byte.
    assert_eq!(fs::read(&fixture.0).unwrap(), original);
    // PDF novo: 2 páginas, conteúdo das páginas 2 e 3.
    let service = PopplerService::new().expect("start service");
    assert_eq!(
        service
            .open_and_validate(&destination, None)
            .expect("open extracted"),
        2
    );
    let result = service
        .selected_text(
            1,
            destination.clone(),
            0,
            (0.0, 0.0),
            (612.0, 792.0),
            false,
            dummy_wake(),
        )
        .recv_timeout(Duration::from_secs(15))
        .expect("selection reply")
        .expect("selection");
    match result {
        crate::page_ops::SelectedText::Text { text, .. } => {
            assert!(text.contains("Pagina dois do documento"), "{text}");
            assert!(!text.contains("Documento de teste"), "{text}");
        }
        other => panic!("expected text, got {other:?}"),
    }
    service.shutdown();
    let _ = fs::remove_dir_all(&directory);
}

#[test]
fn daily_ocr_with_faithful_tesseract_double() {
    // Dublê fiel: mesmo nome e interface de linha de comando que
    // o código usa (--list-langs; imagem stdout -l por --psm 3
    // tsv), saída TSV no formato real do Tesseract.
    let directory =
        std::env::temp_dir().join(format!("bigpdfview-daily-ocr-{}", std::process::id()));
    let _ = fs::create_dir_all(&directory);
    let double = directory.join("tesseract");
    fs::write(
        &double,
        "#!/bin/sh\n\
         if [ \"$1\" = \"--list-langs\" ]; then\n\
         echo 'List of available languages (2):' >&2\n\
         echo 'eng' >&2\n\
         echo 'por' >&2\n\
         exit 0\n\
         fi\n\
         printf 'level\\tpage_num\\tblock_num\\tpar_num\\tline_num\\tword_num\\tleft\\ttop\\twidth\\theight\\tconf\\ttext\\n'\n\
         printf '5\\t1\\t1\\t1\\t1\\t1\\t500\\t800\\t900\\t120\\t96\\tDocumento\\n'\n\
         printf '5\\t1\\t1\\t1\\t1\\t2\\t1500\\t800\\t900\\t120\\t95\\tescaneado\\n'\n\
         printf '5\\t1\\t1\\t1\\t2\\t1\\t500\\t1100\\t700\\t120\\t94\\tNeftai\\n'\n",
    )
    .expect("write double");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&double, fs::Permissions::from_mode(0o755)).expect("chmod double");
    }
    let languages = crate::ocr::available_languages(&double);
    assert_eq!(
        crate::ocr_language::resolve("auto", &languages, "por")
            .expect("resolve")
            .code,
        "por"
    );

    let png_path = directory.join("pagina.png");
    fs::write(&png_path, b"png de mentira").expect("write png");
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let tsv = crate::ocr::run_tesseract(&double, &png_path, "por", &cancel).expect("run ocr");
    let page = crate::ocr::parse_tsv(&tsv, crate::ocr::OCR_SCALE, (595.0, 842.0), 0);
    assert_eq!(page.text, "Documento escaneado\nNeftai");
    assert_eq!(page.search("neftai", false, false, 842.0).len(), 1);
    assert!(page
        .text_in_rect((0.0, 0.0, 595.0, 842.0))
        .contains("escaneado"));

    // Cancelamento mata o processo e avisa em português.
    let slow = directory.join("tesseract-lento");
    fs::write(&slow, "#!/bin/sh\nsleep 30\n").expect("write slow double");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&slow, fs::Permissions::from_mode(0o755)).expect("chmod slow");
    }
    let cancel = std::sync::atomic::AtomicBool::new(true);
    let error =
        crate::ocr::run_tesseract(&slow, &png_path, "por", &cancel).expect_err("cancelled ocr");
    assert_eq!(error, "Recognition cancelled.");
    let _ = fs::remove_dir_all(&directory);
}

#[test]
fn open_async_opens_and_reports_errors_without_blocking() {
    // Abertura assíncrona (lote 3): validar fora da thread de quem
    // chama, com resposta por canal — sucesso, senha e arquivo
    // inválido chegam como resultado, nunca como espera eterna.
    let service = service_with_owner(3);
    let wake: crate::ui_dispatch::WakeFn = std::sync::Arc::new(|| {});
    let opened = service
        .open_async(
            3,
            1,
            PathBuf::from("tests/fixtures/medium.pdf"),
            None,
            wake.clone(),
        )
        .recv_timeout(Duration::from_secs(15))
        .expect("open reply")
        .expect("open medium");
    assert_eq!(opened, 26);
    let missing = service
        .open_async(
            3,
            2,
            PathBuf::from("tests/fixtures/nao-existe.pdf"),
            None,
            wake,
        )
        .recv_timeout(Duration::from_secs(15))
        .expect("open error reply");
    assert!(missing.is_err(), "arquivo inexistente é erro claro");
    service.shutdown();
}

#[test]
fn print_preview_coalesces_and_last_generation_wins() {
    // Mudança de controle no diálogo coalesce a prévia: pedidos
    // seguidos do mesmo dono respondem todos (cancelado ou
    // pronto), e o último — o que a pessoa está vendo — vem
    // pronto, sem travar quem pediu.
    let service = service_with_owner(4);
    let wake: crate::ui_dispatch::WakeFn = std::sync::Arc::new(|| {});
    let options = crate::printing::PrintOptions {
        color: crate::printing::PrintColor::Grayscale,
        pages_per_sheet: 16,
        ..crate::printing::PrintOptions::default()
    };
    let path = PathBuf::from("tests/fixtures/medium.pdf");
    let mut receivers = Vec::new();
    for generation in 1..=4 {
        receivers.push(service.print_preview_async(
            4,
            generation,
            &path,
            options.clone(),
            0,
            480,
            wake.clone(),
        ));
    }
    let mut cancelled = 0;
    for receiver in &receivers[..3] {
        match receiver.recv_timeout(Duration::from_secs(30)) {
            Ok(Err(error)) if error.contains("cancelled") => cancelled += 1,
            Ok(Ok(_)) => {}
            other => panic!("prévia antiga respondeu estranho: {other:?}"),
        }
    }
    let image = receivers[3]
        .recv_timeout(Duration::from_secs(30))
        .expect("last preview reply")
        .expect("last preview");
    assert!(image.width > 0 && image.height > 0);
    assert!(
        image.width.max(image.height) <= 480,
        "prévia no tamanho exibido, não em 300 dpi: {}x{}",
        image.width,
        image.height
    );
    // Cinza de verdade: canais iguais nos pixels opacos amostrados.
    let mut checked = 0;
    for pixel in image.pixels.as_chunks::<4>().0.iter().step_by(997) {
        if pixel[3] > 200 {
            assert_eq!(pixel[0], pixel[1], "prévia em cinza");
            assert_eq!(pixel[1], pixel[2], "prévia em cinza");
            checked += 1;
        }
    }
    assert!(checked > 0, "amostrou pixel opaco da prévia");
    let _ = cancelled;
    service.shutdown();
}

/// Medição da prévia de impressão com documento grande (477
/// páginas): render no tamanho exibido (300) contra o antigo
/// (480) e prévia pedida junto com a sonda do diálogo (tamanhos
/// em segundo plano não seguram a prévia).
/// Rodar com: cargo test --release bench_preview -- --ignored --nocapture
#[test]
#[ignore = "benchmark manual da prévia de impressão"]
fn bench_preview() {
    let service = service_with_owner(40);
    let path = PathBuf::from("tests/fixtures/large-long.pdf");
    let options = crate::printing::PrintOptions::default();
    for dimension in [480, 300] {
        let start = Instant::now();
        let image = service
            .print_preview_blocking(&path, options.clone(), 0, dimension)
            .expect("preview");
        println!(
            "prévia {dimension}px: {:?} ({}x{})",
            start.elapsed(),
            image.width,
            image.height
        );
    }
    // Sonda do diálogo (tamanhos + inspeção em segundo plano) e
    // prévia ao mesmo tempo, como ao abrir o diálogo.
    let probe_service = PopplerService::new().expect("probe handle");
    let probe_path = path.clone();
    let probe = std::thread::spawn(move || {
        let start = Instant::now();
        let sizes = probe_service
            .page_sizes_blocking_background(&probe_path)
            .expect("sizes");
        let _ = probe_service.inspect_blocking_background(&probe_path);
        println!("sonda: {:?} ({} tamanhos)", start.elapsed(), sizes.len());
    });
    let wake: crate::ui_dispatch::WakeFn = std::sync::Arc::new(|| {});
    let start = Instant::now();
    let receiver = service.print_preview_async(40, 1, &path, options, 0, 300, wake);
    let image = receiver
        .recv_timeout(Duration::from_secs(30))
        .expect("preview reply")
        .expect("preview");
    println!(
        "prévia com sonda junto: {:?} ({}x{})",
        start.elapsed(),
        image.width,
        image.height
    );
    probe.join().expect("probe thread");
    service.shutdown();
}

#[test]
fn page_info_dedup_answers_every_requester_and_caps_queue() {
    // PageInfo com dono: pedido repetido da mesma página funde e
    // responde a todos (o portão de permissão de cópia não pode
    // ficar sem resposta); pedidos demais respondem cancelado em
    // vez de acumular sem teto atrás da página principal.
    let service = service_with_owner(6);
    let wake: crate::ui_dispatch::WakeFn = std::sync::Arc::new(|| {});
    let path = PathBuf::from("tests/fixtures/medium.pdf");
    let first = service.page_text_info(6, path.clone(), 0, wake.clone());
    let second = service.page_text_info(6, path.clone(), 0, wake.clone());
    for receiver in [first, second] {
        let info = receiver
            .recv_timeout(Duration::from_secs(15))
            .expect("page info reply")
            .expect("page info");
        assert_eq!(info.page_index, 0);
    }
    let mut receivers = Vec::new();
    for page in 0..24 {
        receivers.push(service.page_text_info(6, path.clone(), page, wake.clone()));
    }
    let mut answered = 0;
    for receiver in receivers {
        if receiver.recv_timeout(Duration::from_secs(30)).is_ok() {
            answered += 1;
        }
    }
    assert_eq!(answered, 24, "todo pedido responde, nem que cancelado");
    service.shutdown();
}

#[test]
fn search_works_again_after_cancelling() {
    // Cancelar marcava a geração com u64::MAX e o `max` da fila
    // envenenava as buscas seguintes da aba: cancelar e buscar de
    // novo precisa funcionar.
    let service = service_with_owner(7);
    let path = PathBuf::from("tests/fixtures/large-long.pdf");
    service.search(
        7,
        1,
        path.clone(),
        "zzzzqqxx".to_string(),
        poppler::FindFlags::empty(),
        0,
    );
    service.cancel_search(7);
    service.search(
        7,
        2,
        path,
        "Ghostscript".to_string(),
        poppler::FindFlags::empty(),
        0,
    );
    loop {
        if let ServiceEvent::SearchDone {
            generation, result, ..
        } = wait_event(&service, 7)
        {
            assert_eq!(generation, 2, "só a busca nova termina");
            assert!(!result.expect("search").matches.is_empty());
            break;
        }
    }
    service.shutdown();
}

/// Medição manual de um PDF qualquer (não entra fixture dele):
/// BIGPDFVIEW_BENCH_PDF=/caminho.pdf cargo test --release bench_pdf_externo -- --ignored --nocapture
#[test]
#[ignore = "benchmark manual de PDF externo"]
fn bench_pdf_externo() {
    let path = PathBuf::from(std::env::var("BIGPDFVIEW_BENCH_PDF").expect("BIGPDFVIEW_BENCH_PDF"));
    let service = service_with_owner(99);
    // Abertura em modo ajuste, tamanho desconhecido: um render só.
    let start = Instant::now();
    service.request_with_fit(
        99,
        path.clone(),
        0,
        1.0,
        1.0,
        0,
        Some(crate::engine::FitSpec {
            mode: crate::viewer_state::ZoomMode::FitPage,
            viewport_width: 900,
            viewport_height: 700,
            layout_mode: crate::viewer_state::LayoutMode::SinglePage,
        }),
    );
    let rendered = wait_page(&service, 99);
    println!(
        "abertura fit: {:?} (zoom {:.3}, {}x{})",
        start.elapsed(),
        rendered.zoom,
        rendered.width,
        rendered.height
    );
    // Prévia logo depois: reusa o raster guardado.
    let options = crate::printing::PrintOptions::default();
    for i in 0..3 {
        let start = Instant::now();
        let image = service
            .print_preview_blocking(&path, options.clone(), 0, 300)
            .expect("preview");
        println!(
            "prévia 300px #{i}: {:?} ({}x{})",
            start.elapsed(),
            image.width,
            image.height
        );
    }
    // Zoom menor: reduz o raster guardado.
    let start = Instant::now();
    service.request(99, path.clone(), 0, rendered.zoom / 2.0, 1.0, 0);
    let smaller = wait_page(&service, 99);
    println!(
        "zoom metade: {:?} ({}x{})",
        start.elapsed(),
        smaller.width,
        smaller.height
    );
    // Navegar até a última página e abrir a prévia da folha 1:
    // a capa guardada por página reusa, sem decodificar de novo
    // (antes só a última explícita ficava guardada).
    let last = rendered.page_count - 1;
    service.request(99, path.clone(), last, rendered.zoom, 1.0, 0);
    let _ = wait_page(&service, 99);
    let start = Instant::now();
    let image = service
        .print_preview_blocking(&path, options.clone(), 0, 300)
        .expect("preview after last page");
    println!(
        "prévia após última página: {:?} ({}x{})",
        start.elapsed(),
        image.width,
        image.height
    );
    let start = Instant::now();
    service.request(99, path.clone(), 0, rendered.zoom, 1.0, 0);
    let _ = wait_page(&service, 99);
    println!("voltar à capa: {:?}", start.elapsed());
    // Zoom maior que o guardado: renderiza de verdade.
    let start = Instant::now();
    service.request(99, path.clone(), 0, 1.0, 1.0, 0);
    let bigger = wait_page(&service, 99);
    println!(
        "zoom 100%: {:?} ({}x{})",
        start.elapsed(),
        bigger.width,
        bigger.height
    );
    service.shutdown();

    // Etapas da abertura num serviço novo, como na tela:
    // validar, sumário, tamanhos e miniaturas de todas as
    // páginas (pool). A primeira página não espera por elas —
    // aqui é só para saber quanto cada uma custa.
    let wake: crate::ui_dispatch::WakeFn = std::sync::Arc::new(|| {});
    let service = service_with_owner(99);
    let start = Instant::now();
    let pages = service
        .open_async(99, 1, path.clone(), None, wake.clone())
        .recv_timeout(Duration::from_secs(15))
        .expect("open reply")
        .expect("open");
    println!("validar abertura: {:?}", start.elapsed());
    let start = Instant::now();
    let _ = service
        .outline(99, 1, path.clone(), wake.clone())
        .recv_timeout(Duration::from_secs(15))
        .expect("outline reply");
    println!("sumário: {:?}", start.elapsed());
    let start = Instant::now();
    let _ = service.page_sizes_blocking(&path).expect("sizes");
    println!("tamanhos: {:?}", start.elapsed());
    let start = Instant::now();
    let receivers: Vec<_> = (0..pages)
        .map(|page| service.thumbnail(99, 1, path.clone(), page, 0, 184, wake.clone(), false))
        .collect();
    for receiver in receivers {
        let _ = receiver
            .recv_timeout(Duration::from_secs(15))
            .expect("thumbnail reply");
    }
    println!("miniaturas ({pages} páginas): {:?}", start.elapsed());
    service.shutdown();

    // Página lembrada em disco: primeira abertura grava (pasta
    // própria da medição), reabrir mostra sem decodificar.
    let cache_dir = std::env::temp_dir().join(format!(
        "bigpdfview-bench-page-cache-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&cache_dir);
    std::env::set_var("BIGPDFVIEW_PAGE_CACHE_DIR", &cache_dir);
    crate::page_cache::set_enabled(true);
    let fit = || {
        Some(crate::engine::FitSpec {
            mode: crate::viewer_state::ZoomMode::FitPage,
            viewport_width: 900,
            viewport_height: 700,
            layout_mode: crate::viewer_state::LayoutMode::SinglePage,
        })
    };
    let service = service_with_owner(99);
    let start = Instant::now();
    service.request_with_fit(99, path.clone(), 0, 1.0, 1.0, 0, fit());
    let _ = wait_page(&service, 99);
    println!(
        "abertura fit (grava página lembrada): {:?}",
        start.elapsed()
    );
    // A gravação é fora da thread: espera o arquivo nascer.
    let deadline = Instant::now() + Duration::from_secs(15);
    while crate::page_cache::total_size(&cache_dir) == 0 {
        assert!(Instant::now() < deadline, "página lembrada não gravou");
        thread::sleep(Duration::from_millis(2));
    }
    println!(
        "página lembrada: {} bytes",
        crate::page_cache::total_size(&cache_dir)
    );
    service.shutdown();
    for i in 0..3 {
        let service = service_with_owner(99);
        let start = Instant::now();
        let _ = service
            .open_async(99, 1, path.clone(), None, wake.clone())
            .recv_timeout(Duration::from_secs(15))
            .expect("open reply")
            .expect("open");
        service.request_with_fit(99, path.clone(), 0, 1.0, 1.0, 0, fit());
        let _ = wait_page(&service, 99);
        println!(
            "reabertura fit #{i} (página lembrada): {:?}",
            start.elapsed()
        );
        let start = Instant::now();
        let _ = service
            .thumbnail(99, 1, path.clone(), 0, 0, 184, wake.clone(), false)
            .recv_timeout(Duration::from_secs(15))
            .expect("thumbnail reply");
        println!(
            "miniatura da capa #{i} (página lembrada): {:?}",
            start.elapsed()
        );
        service.shutdown();
    }
    crate::page_cache::set_enabled(false);
    std::env::remove_var("BIGPDFVIEW_PAGE_CACHE_DIR");
    let _ = std::fs::remove_dir_all(&cache_dir);
}
