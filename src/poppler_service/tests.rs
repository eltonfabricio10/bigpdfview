//! Testes do serviço Poppler único: prioridade, cancelamento,
//! fatias, cache de documentos, senha e não-regressão de parse.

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
            "gpdfview-service-test-{}-{id}.pdf",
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
            "gpdfview-service-test-{}-{id}.pdf",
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
    let directory = std::env::temp_dir().join(format!("gpdfview-validate-{}", std::process::id()));
    let _ = fs::create_dir_all(&directory);
    let path = directory.join("fake.pdf");
    fs::write(&path, b"not a pdf at all").expect("write fake pdf");
    let error = validate_pdf_content(&path).expect_err("corrupt file accepted");
    assert!(error.contains("não é um PDF válido"), "unexpected: {error}");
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
    // fica só na memória do serviço.
    let directory =
        std::env::temp_dir().join(format!("gpdfview-service-encrypted-{}", std::process::id()));
    let _ = fs::create_dir_all(&directory);
    let encoded = fs::read_to_string("tests/fixtures/encrypted.pdf.b64").expect("read b64 fixture");
    let path = directory.join("encrypted.pdf");
    fs::write(&path, decode_base64(&encoded)).expect("write decoded fixture");

    let error = validate_pdf_content(&path).expect_err("encrypted accepted");
    assert!(error.contains("protegido por senha"), "unexpected: {error}");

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
    let page = wait_page(&service, 1);
    assert_eq!(page.page_count, page_count);
    service.shutdown();
    let _ = fs::remove_dir_all(&directory);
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
    assert!(!entries.is_empty());
    let page_of = |title: &str| {
        entries
            .iter()
            .find(|entry| entry.title == title)
            .map(|entry| entry.page_index + 1)
    };
    assert_eq!(page_of("Introduction"), Some(7));
    assert_eq!(page_of("News"), Some(11));
    assert_eq!(page_of("Ghostscript Release Dates"), Some(13));
    service.shutdown();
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
    assert!((page.stride as usize) * (page.height as usize) <= 128 * 1024 * 1024);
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
        receivers.push(service.thumbnail(9, 1, path.clone(), page, 0, 184, wake.clone()));
    }
    // Barra refeita: geração nova cancela as miniaturas velhas
    // ainda na fila (resposta cancelada, sem renderizar).
    let fresh = service.thumbnail(9, 2, path, 0, 0, 184, wake);
    let mut cancelled = 0;
    for receiver in receivers {
        if let Ok(Err(_)) = receiver.recv_timeout(Duration::from_secs(15)) {
            cancelled += 1;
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
fn metadata_and_navigation_do_not_reparse_the_document() {
    // Validação fundida + metadados cacheados: abrir, renderizar,
    // tamanhos, sumário e propriedades = uma parse só. O cache de
    // documentos é global (2 documentos) e outros testes em
    // paralelo podem despejar este; tenta com cópias novas até
    // uma rodada sem despejo provar o mecanismo.
    for _attempt in 0..5 {
        let id = NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "gpdfview-service-noreparse-{}-{id}.pdf",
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
        assert!(properties.iter().any(|(name, _)| name == "Páginas"));
        let opens = service.opens_for_path(&path) - opens_before;
        service.shutdown();
        let _ = fs::remove_file(&path);
        if opens == 1 {
            return;
        }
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
            receivers.push(service.thumbnail(1, 1, path.clone(), page, 0, 184, wake.clone()));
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
        receivers.push(service.thumbnail(4, 1, path.clone(), page, 0, 184, wake.clone()));
    }
    let key = service.owner_key(4);
    let queue = service.shared.lock_queue();
    let prefetches = queue
        .jobs
        .iter()
        .filter(|job| job.owner == Some(key) && job.priority == Priority::Prefetch)
        .count();
    let thumbnails = queue
        .jobs
        .iter()
        .filter(|job| job.owner == Some(key) && job.priority == Priority::Thumbnail)
        .count();
    drop(queue);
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
