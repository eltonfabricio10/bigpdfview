//! Download do motor e da voz natural, só com o sim explícito
//! da pessoa: diálogo nomeando tamanho, origem oficial e
//! licença; progresso com cancelar; conferência de tamanho e
//! hash de cada arquivo; tudo numa pasta temporária dentro da
//! pasta da voz e só promovido no sucesso — falha ou
//! cancelamento não instala nada pela metade e oferece de novo.

use gtk4 as gtk;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::{AdwDialogExt, AlertDialogExt};

use std::cell::Cell;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::i18n::{tr, trf};
use crate::voice::{self, Voice};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum DownloadOutcome {
    Done,
    Cancelled,
    Failed,
}

/// Um download por vez no programa inteiro.
static DOWNLOADING: AtomicBool = AtomicBool::new(false);

struct Plan {
    root: PathBuf,
    voice: &'static Voice,
    python: PathBuf,
    python_minor: u32,
    curl: PathBuf,
    need_engine: bool,
    need_voice: bool,
}

impl Plan {
    fn total_size(&self) -> u64 {
        let engine = if self.need_engine {
            voice::engine_download_size(self.python_minor)
        } else {
            0
        };
        let voice_size = if self.need_voice {
            self.voice.download_size()
        } else {
            0
        };
        engine + voice_size
    }

    fn what(&self) -> String {
        match (self.need_engine, self.need_voice) {
            (true, true) => trf(
                "voice engine + {voice} voice",
                &[("voice", self.voice.label())],
            ),
            (true, false) => tr("voice engine"),
            _ => trf("{voice} voice", &[("voice", self.voice.label())]),
        }
    }
}

/// Monta o plano conferindo o que a máquina tem (Python, curl,
/// HOME). Erro já em texto claro; nada baixa nesse caso.
fn build_plan(voice: &'static Voice) -> Result<Plan, String> {
    let Some(root) = voice::voice_root() else {
        return Err(tr(
            "The natural voice could not be saved because the user folder (HOME) was not found.",
        ));
    };
    let (python, python_minor) = voice::system_python()?;
    let Some(curl) = voice::find_program("curl") else {
        return Err(tr(
            "Downloading the natural voice needs curl installed, which was not found on this computer.",
        ));
    };
    Ok(Plan {
        need_engine: !voice::engine_installed_for(&root, python_minor),
        need_voice: !voice::voice_installed(&root, voice),
        root,
        voice,
        python,
        python_minor,
        curl,
    })
}

/// Pergunta antes de baixar (tamanho, origem, licença) e, com o
/// sim, baixa com progresso e cancelar. `on_done` roda uma vez,
/// no fim de tudo — inclusive quando a pessoa recusa (Cancelled)
/// ou a máquina não serve (Failed, com o aviso já mostrado).
pub(crate) fn confirm_and_download(
    parent: &gtk::Widget,
    voice: &'static Voice,
    on_done: Rc<dyn Fn(DownloadOutcome)>,
) {
    if DOWNLOADING.load(Ordering::SeqCst) {
        crate::dialogs::show_error_dialog(
            parent,
            &tr("Download the natural voice"),
            &tr("Another voice download is already running. Wait for it to finish."),
        );
        on_done(DownloadOutcome::Failed);
        return;
    }
    let plan = match build_plan(voice) {
        Ok(plan) => plan,
        Err(message) => {
            crate::dialogs::show_error_dialog(parent, &tr("Download the natural voice"), &message);
            on_done(DownloadOutcome::Failed);
            return;
        }
    };
    if !plan.need_engine && !plan.need_voice {
        on_done(DownloadOutcome::Done);
        return;
    }
    let body = trf(
        "Reading aloud uses a natural voice (Piper) that is not downloaded yet.\n\nDownload size: about {size} ({what}).\nSource: the official piper-tts package on PyPI and the official rhasspy/piper-voices voices on Hugging Face.\nLicense: the engine is free software (GPL-3.0-or-later) and the voice data is CC0/CC-BY; the voice license card stays next to the voice.\n\nIt is saved only in your user folder and can be removed in Settings. Download now?",
        &[
            (
                "size",
                crate::engine::human_file_size(plan.total_size()),
            ),
            ("what", plan.what()),
        ],
    );
    let dialog = adw::AlertDialog::builder()
        .heading(tr("Download the natural voice?"))
        .body(body)
        .build();
    dialog.add_response("cancel", &tr("Not now"));
    dialog.add_response("download", &tr("Download"));
    dialog.set_response_appearance("download", adw::ResponseAppearance::Suggested);
    // Enter distraído não baixa 140 MB: padrão é "Agora não".
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    let parent_for_download = parent.clone();
    dialog.connect_response(None, move |_, response| {
        if response == "download" {
            start_download(&parent_for_download, voice, on_done.clone());
        } else {
            on_done(DownloadOutcome::Cancelled);
        }
    });
    dialog.present(Some(parent));
}

/// Baixa com progresso e cancelar; falha oferece tentar de novo.
fn start_download(
    parent: &gtk::Widget,
    voice: &'static Voice,
    on_done: Rc<dyn Fn(DownloadOutcome)>,
) {
    if DOWNLOADING.swap(true, Ordering::SeqCst) {
        on_done(DownloadOutcome::Failed);
        return;
    }
    let plan = match build_plan(voice) {
        Ok(plan) => plan,
        Err(message) => {
            DOWNLOADING.store(false, Ordering::SeqCst);
            crate::dialogs::show_error_dialog(parent, &tr("Download the natural voice"), &message);
            on_done(DownloadOutcome::Failed);
            return;
        }
    };
    let total = plan.total_size();
    let shared = Arc::new(Shared {
        progress: Mutex::new(Progress {
            downloaded: 0,
            total,
            item: String::new(),
        }),
        cancel: AtomicBool::new(false),
        child: Mutex::new(None),
    });

    let bar = gtk::ProgressBar::new();
    bar.set_show_text(false);
    let label = gtk::Label::new(None);
    label.set_xalign(0.0);
    label.set_wrap(true);
    label.add_css_class("dim-label");
    let extra = gtk::Box::new(gtk::Orientation::Vertical, 8);
    extra.append(&bar);
    extra.append(&label);

    let dialog = adw::AlertDialog::builder()
        .heading(tr("Downloading the natural voice"))
        .body(tr(
            "This happens only once. You can keep using the document; cancel stops the download and installs nothing.",
        ))
        .build();
    dialog.set_extra_child(Some(&extra));
    dialog.add_response("cancel", &tr("Cancel"));
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    let finished = Rc::new(Cell::new(false));
    {
        let shared = shared.clone();
        let finished = finished.clone();
        dialog.connect_response(None, move |_, response| {
            if response == "cancel" && !finished.get() {
                shared.cancel.store(true, Ordering::SeqCst);
                if let Ok(mut slot) = shared.child.lock() {
                    if let Some(child) = slot.as_mut() {
                        let _ = child.kill();
                    }
                }
            }
        });
    }
    dialog.present(Some(parent));

    let (sender, receiver) = std::sync::mpsc::channel::<Result<(), Fail>>();
    {
        let shared = shared.clone();
        std::thread::spawn(move || {
            let result = run_download(&plan, &shared);
            let _ = sender.send(result);
        });
    }

    let parent = parent.clone();
    gtk::glib::timeout_add_local(Duration::from_millis(200), move || {
        if let Ok(progress) = shared.progress.lock() {
            let fraction = if progress.total > 0 {
                (progress.downloaded as f64 / progress.total as f64).clamp(0.0, 1.0)
            } else {
                0.0
            };
            bar.set_fraction(fraction);
            label.set_text(&trf(
                "{done} of {total} — {item}",
                &[
                    ("done", crate::engine::human_file_size(progress.downloaded)),
                    ("total", crate::engine::human_file_size(progress.total)),
                    ("item", progress.item.clone()),
                ],
            ));
        }
        match receiver.try_recv() {
            Err(std::sync::mpsc::TryRecvError::Empty) => gtk::glib::ControlFlow::Continue,
            result => {
                finished.set(true);
                DOWNLOADING.store(false, Ordering::SeqCst);
                dialog.close();
                match result {
                    Ok(Ok(())) => on_done(DownloadOutcome::Done),
                    Ok(Err(Fail::Cancelled)) => on_done(DownloadOutcome::Cancelled),
                    Ok(Err(Fail::Error(message))) => {
                        offer_retry(&parent, voice, &message, on_done.clone())
                    }
                    Err(_) => on_done(DownloadOutcome::Failed),
                }
                gtk::glib::ControlFlow::Break
            }
        }
    });
}

fn offer_retry(
    parent: &gtk::Widget,
    voice: &'static Voice,
    message: &str,
    on_done: Rc<dyn Fn(DownloadOutcome)>,
) {
    let dialog = adw::AlertDialog::builder()
        .heading(tr("The download did not finish"))
        .body(trf(
            "Nothing was installed. You can try again.\n\n{message}",
            &[("message", message.to_string())],
        ))
        .build();
    dialog.add_response("close", &tr("Close"));
    dialog.add_response("retry", &tr("Try again"));
    dialog.set_response_appearance("retry", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("close"));
    dialog.set_close_response("close");
    let parent_for_retry = parent.clone();
    dialog.connect_response(None, move |_, response| {
        if response == "retry" {
            start_download(&parent_for_retry, voice, on_done.clone());
        } else {
            on_done(DownloadOutcome::Failed);
        }
    });
    dialog.present(Some(parent));
}

struct Progress {
    downloaded: u64,
    total: u64,
    item: String,
}

struct Shared {
    progress: Mutex<Progress>,
    cancel: AtomicBool,
    child: Mutex<Option<Child>>,
}

enum Fail {
    Cancelled,
    Error(String),
}

fn system_error(message: String, detail: &str) -> Fail {
    Fail::Error(format!(
        "{message}\n\n{}",
        trf("System detail: {detail}", &[("detail", detail.to_string())])
    ))
}

struct Item {
    label: String,
    url: String,
    size: u64,
    /// (é SHA-256?, resumo esperado em hexadecimal)
    hash: (bool, &'static str),
    /// Destino dentro da pasta temporária.
    dest: PathBuf,
    /// Wheel: descompactar no motor depois de baixar.
    extract: bool,
}

fn plan_items(plan: &Plan, staging: &Path) -> Vec<Item> {
    let mut items = Vec::new();
    if plan.need_engine {
        for wheel in voice::engine_wheels(plan.python_minor).unwrap_or_default() {
            let file_name = wheel.url.rsplit('/').next().unwrap_or("wheel.whl");
            items.push(Item {
                label: wheel.name.to_string(),
                url: wheel.url.to_string(),
                size: wheel.size,
                hash: (true, wheel.sha256),
                dest: staging.join("wheels").join(file_name),
                extract: true,
            });
        }
    }
    if plan.need_voice {
        let voice = plan.voice;
        for (name, size, md5) in [
            (voice.onnx_name(), voice::VOICE_ONNX_SIZE, voice.onnx_md5),
            (voice.json_name(), voice.json_size, voice.json_md5),
            ("MODEL_CARD".to_string(), voice.card_size, voice.card_md5),
        ] {
            items.push(Item {
                label: trf("{voice} voice", &[("voice", voice.label())]),
                url: voice.file_url(&name),
                size,
                hash: (false, md5),
                dest: staging.join("voice").join(&name),
                extract: false,
            });
        }
    }
    items
}

/// O trabalho da thread: baixar, conferir, descompactar e só
/// então promover. Qualquer falha apaga a pasta temporária e
/// não toca no que já estava instalado.
fn run_download(plan: &Plan, shared: &Shared) -> Result<(), Fail> {
    let staging = plan.root.join(format!(".baixando-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&staging);
    let result = run_download_inner(plan, shared, &staging);
    let _ = std::fs::remove_dir_all(&staging);
    result
}

fn run_download_inner(plan: &Plan, shared: &Shared, staging: &Path) -> Result<(), Fail> {
    std::fs::create_dir_all(staging.join("wheels")).map_err(io_fail)?;
    std::fs::create_dir_all(staging.join("voice")).map_err(io_fail)?;
    std::fs::create_dir_all(staging.join("engine")).map_err(io_fail)?;

    let items = plan_items(plan, staging);
    let mut done_before: u64 = 0;
    for item in &items {
        download_item(plan, shared, item, done_before)?;
        verify_item(item)?;
        done_before += item.size;
        set_progress(shared, done_before, &item.label);
    }

    if plan.need_engine {
        set_progress(shared, done_before, &tr("Installing the voice engine…"));
        for item in items.iter().filter(|item| item.extract) {
            if shared.cancel.load(Ordering::SeqCst) {
                return Err(Fail::Cancelled);
            }
            extract_wheel(plan, shared, &item.dest, &staging.join("engine"))?;
        }
        std::fs::write(
            staging.join("engine").join(voice::ENGINE_MARKER),
            voice::engine_marker_text(plan.python_minor),
        )
        .map_err(io_fail)?;
    }

    // Promoção: mesmo sistema de arquivos (a temporária mora
    // dentro da pasta da voz), troca de pasta de uma vez.
    std::fs::create_dir_all(&plan.root).map_err(io_fail)?;
    if plan.need_engine {
        let target = voice::engine_dir(&plan.root);
        let _ = std::fs::remove_dir_all(&target);
        std::fs::rename(staging.join("engine"), &target).map_err(io_fail)?;
    }
    if plan.need_voice {
        let target = voice::voice_dir(&plan.root, plan.voice);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(io_fail)?;
        }
        let _ = std::fs::remove_dir_all(&target);
        std::fs::rename(staging.join("voice"), &target).map_err(io_fail)?;
    }
    Ok(())
}

fn io_fail(error: std::io::Error) -> Fail {
    system_error(
        tr("The natural voice could not be saved in your user folder."),
        &error.to_string(),
    )
}

fn set_progress(shared: &Shared, downloaded: u64, item: &str) {
    if let Ok(mut progress) = shared.progress.lock() {
        progress.downloaded = downloaded;
        progress.item = item.to_string();
    }
}

fn download_item(plan: &Plan, shared: &Shared, item: &Item, done_before: u64) -> Result<(), Fail> {
    if shared.cancel.load(Ordering::SeqCst) {
        return Err(Fail::Cancelled);
    }
    set_progress(shared, done_before, &item.label);
    let partial = item.dest.with_extension("part");
    let mut command = Command::new(&plan.curl);
    command
        .args(["-L", "--fail", "--silent", "--show-error", "--output"])
        .arg(&partial)
        .arg(&item.url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|error| system_error(tr("The download could not start."), &error.to_string()))?;
    let mut stderr = child.stderr.take();
    if let Ok(mut slot) = shared.child.lock() {
        *slot = Some(child);
    }
    let status = loop {
        if let Ok(meta) = std::fs::metadata(&partial) {
            set_progress(shared, done_before + meta.len().min(item.size), &item.label);
        }
        let done = match shared.child.lock() {
            Ok(mut slot) => match slot.as_mut() {
                Some(child) => match child.try_wait() {
                    Ok(Some(status)) => Some(status),
                    Ok(None) => None,
                    Err(_) => break None,
                },
                None => break None,
            },
            Err(_) => break None,
        };
        if let Some(status) = done {
            break Some(status);
        }
        std::thread::sleep(Duration::from_millis(150));
    };
    if let Ok(mut slot) = shared.child.lock() {
        *slot = None;
    }
    if shared.cancel.load(Ordering::SeqCst) {
        let _ = std::fs::remove_file(&partial);
        return Err(Fail::Cancelled);
    }
    match status {
        Some(status) if status.success() => std::fs::rename(&partial, &item.dest).map_err(io_fail),
        _ => {
            let mut detail = String::new();
            if let Some(mut pipe) = stderr.take() {
                let _ = pipe.read_to_string(&mut detail);
            }
            let _ = std::fs::remove_file(&partial);
            Err(system_error(
                trf(
                    "Downloading {item} failed. Check the internet connection and try again.",
                    &[("item", item.label.clone())],
                ),
                detail.trim(),
            ))
        }
    }
}

fn verify_item(item: &Item) -> Result<(), Fail> {
    let size = std::fs::metadata(&item.dest)
        .map(|meta| meta.len())
        .unwrap_or(0);
    let digest = if item.hash.0 {
        crate::voice_hash::sha256_file_hex(&item.dest)
    } else {
        crate::voice_hash::md5_file_hex(&item.dest)
    }
    .unwrap_or_default();
    if size != item.size || digest != item.hash.1 {
        return Err(Fail::Error(trf(
            "The downloaded {item} did not match the expected size and check, so it was discarded. Try again.",
            &[("item", item.label.clone())],
        )));
    }
    Ok(())
}

fn extract_wheel(plan: &Plan, shared: &Shared, wheel: &Path, engine: &Path) -> Result<(), Fail> {
    let mut command = Command::new(&plan.python);
    command
        .args(["-m", "zipfile", "-e"])
        .arg(wheel)
        .arg(engine)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut child = command.spawn().map_err(|error| {
        system_error(
            tr("The voice engine could not be unpacked."),
            &error.to_string(),
        )
    })?;
    let mut stderr = child.stderr.take();
    if let Ok(mut slot) = shared.child.lock() {
        *slot = Some(child);
    }
    let status = loop {
        let done = match shared.child.lock() {
            Ok(mut slot) => match slot.as_mut() {
                Some(child) => match child.try_wait() {
                    Ok(Some(status)) => Some(status),
                    Ok(None) => None,
                    Err(_) => break None,
                },
                None => break None,
            },
            Err(_) => break None,
        };
        if let Some(status) = done {
            break Some(status);
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    if let Ok(mut slot) = shared.child.lock() {
        *slot = None;
    }
    if shared.cancel.load(Ordering::SeqCst) {
        return Err(Fail::Cancelled);
    }
    match status {
        Some(status) if status.success() => Ok(()),
        _ => {
            let mut detail = String::new();
            if let Some(mut pipe) = stderr.take() {
                let _ = pipe.read_to_string(&mut detail);
            }
            Err(system_error(
                tr("The voice engine could not be unpacked."),
                detail.trim(),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_items_cover_engine_and_voice_with_official_urls() {
        let voice = voice::voice_by_locale("pt_BR").unwrap();
        let plan = Plan {
            root: PathBuf::from("/tmp/bigpdfview-voice-test"),
            voice,
            python: PathBuf::from("python3"),
            python_minor: 12,
            curl: PathBuf::from("curl"),
            need_engine: true,
            need_voice: true,
        };
        let items = plan_items(&plan, Path::new("/tmp/staging"));
        assert_eq!(items.len(), 10);
        assert_eq!(
            items.iter().map(|item| item.size).sum::<u64>(),
            plan.total_size()
        );
        assert!(items[..7].iter().all(|item| item.extract && item.hash.0));
        assert!(items[7..].iter().all(|item| !item.extract && !item.hash.0));
        assert!(items[7].url.ends_with("pt_BR-faber-medium.onnx"));
        assert!(items[9].url.ends_with("/MODEL_CARD"));
        // Só a voz: nenhum wheel.
        let only_voice = Plan {
            need_engine: false,
            ..Plan {
                root: plan.root.clone(),
                voice,
                python: plan.python.clone(),
                python_minor: 12,
                curl: plan.curl.clone(),
                need_engine: true,
                need_voice: true,
            }
        };
        assert_eq!(plan_items(&only_voice, Path::new("/tmp/staging")).len(), 3);
    }

    #[test]
    fn verify_rejects_wrong_content() {
        let dir =
            std::env::temp_dir().join(format!("bigpdfview-voice-verify-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("file.bin");
        std::fs::write(&dest, b"abc").unwrap();
        let good = Item {
            label: "teste".to_string(),
            url: String::new(),
            size: 3,
            hash: (
                true,
                "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            ),
            dest: dest.clone(),
            extract: false,
        };
        assert!(verify_item(&good).is_ok());
        let bad_size = Item {
            size: 4,
            ..Item {
                label: "teste".to_string(),
                url: String::new(),
                size: 3,
                hash: good.hash,
                dest: dest.clone(),
                extract: false,
            }
        };
        assert!(verify_item(&bad_size).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
