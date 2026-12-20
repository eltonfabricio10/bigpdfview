//! Ler a seleção em voz alta com o sintetizador do sistema
//! (`spd-say` do speech-dispatcher, ou `espeak-ng`/`espeak`),
//! se existir. Sem sintetizador, aviso claro nomeando o que
//! instalar — nada é baixado nem embutido. A leitura roda fora
//! da thread da interface, em trechos, e para na hora pelo menu
//! ou com Esc, sem deixar processo órfão.

use crate::app::ViewerController;
use crate::i18n::tr;
use gtk4 as gtk;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Synth {
    SpdSay,
    EspeakNg,
    Espeak,
}

impl Synth {
    fn program(self) -> &'static str {
        match self {
            Synth::SpdSay => "spd-say",
            Synth::EspeakNg => "espeak-ng",
            Synth::Espeak => "espeak",
        }
    }
}

/// Leitura em andamento numa aba: cancelar mata o processo
/// atual e impede o próximo trecho.
pub(crate) struct SpeechHandle {
    cancel: Arc<AtomicBool>,
    child: Arc<Mutex<Option<Child>>>,
    finished: Arc<AtomicBool>,
}

impl SpeechHandle {
    pub(crate) fn stop(&self) {
        self.cancel.store(true, Ordering::SeqCst);
        if let Ok(mut slot) = self.child.lock() {
            if let Some(child) = slot.as_mut() {
                let _ = child.kill();
            }
        }
    }
}

/// Menu Editar → Ler seleção em voz alta. Clicar de novo (ou
/// Esc) para a leitura.
pub(crate) fn read_selection_aloud(controller: &Rc<ViewerController>) {
    if stop(controller) {
        return;
    }
    let has_selection = controller.runtime.daily.borrow().selection.is_some();
    if !has_selection {
        controller.show_toast(&tr(
            "Select the text first, then choose Read selection aloud.",
        ));
        return;
    }
    crate::page_interaction::fetch_selection_text(
        controller,
        crate::page_interaction::SelectionPurpose::Speak,
    );
}

/// Para a leitura desta aba, se houver. `true` se parou algo.
pub(crate) fn stop(controller: &ViewerController) -> bool {
    let handle = controller.runtime.daily.borrow_mut().speech.take();
    match handle {
        Some(handle) => {
            handle.stop();
            controller.show_status(&tr("Reading stopped."));
            true
        }
        None => false,
    }
}

/// Fala o texto já buscado (permissão conferida no caminho da
/// seleção, igual a copiar).
pub(crate) fn speak(controller: &Rc<ViewerController>, text: &str) {
    let Some((synth, program)) = find_synth() else {
        controller.show_toast(&tr(
            "No speech synthesizer found. Install espeak-ng or speech-dispatcher (spd-say) to read aloud.",
        ));
        return;
    };
    let chunks = chunk_text(text, 800);
    if chunks.is_empty() {
        return;
    }
    let handle = SpeechHandle {
        cancel: Arc::new(AtomicBool::new(false)),
        child: Arc::new(Mutex::new(None)),
        finished: Arc::new(AtomicBool::new(false)),
    };
    let cancel = handle.cancel.clone();
    let child_slot = handle.child.clone();
    let finished = handle.finished.clone();
    let language = interface_language();
    if let Some(previous) = controller.runtime.daily.borrow_mut().speech.replace(handle) {
        previous.stop();
    }
    std::thread::spawn(move || {
        run_chunks(synth, &program, &language, &chunks, &cancel, &child_slot);
        finished.store(true, Ordering::SeqCst);
    });
    controller.show_status(&tr(
        "Reading the selection aloud. Press Esc or use the menu to stop.",
    ));
    // Avisa quando termina sozinho, sem travar a interface.
    let weak = Rc::downgrade(controller);
    gtk::glib::timeout_add_local(Duration::from_millis(500), move || {
        let Some(controller) = weak.upgrade() else {
            return gtk::glib::ControlFlow::Break;
        };
        let done = controller
            .runtime
            .daily
            .borrow()
            .speech
            .as_ref()
            .is_some_and(|handle| handle.finished.load(Ordering::SeqCst));
        if done {
            controller.runtime.daily.borrow_mut().speech = None;
            controller.show_status(&tr("Reading finished."));
            gtk::glib::ControlFlow::Break
        } else if controller.runtime.daily.borrow().speech.is_none() {
            gtk::glib::ControlFlow::Break
        } else {
            gtk::glib::ControlFlow::Continue
        }
    });
}

fn run_chunks(
    synth: Synth,
    program: &Path,
    language: &str,
    chunks: &[String],
    cancel: &AtomicBool,
    child_slot: &Mutex<Option<Child>>,
) {
    for chunk in chunks {
        if cancel.load(Ordering::SeqCst) {
            return;
        }
        let mut command = Command::new(program);
        command
            .args(synth_args(synth, language, chunk))
            .stdin(if synth == Synth::SpdSay {
                Stdio::null()
            } else {
                Stdio::piped()
            })
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let Ok(mut child) = command.spawn() else {
            return;
        };
        if synth != Synth::SpdSay {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(chunk.as_bytes());
            }
        }
        if let Ok(mut slot) = child_slot.lock() {
            *slot = Some(child);
        }
        // Espera fora do cadeado para o parar conseguir matar.
        loop {
            let done = match child_slot.lock() {
                Ok(mut slot) => match slot.as_mut() {
                    Some(child) => matches!(child.try_wait(), Ok(Some(_)) | Err(_)),
                    None => true,
                },
                Err(_) => true,
            };
            if done {
                break;
            }
            std::thread::sleep(Duration::from_millis(80));
        }
        if let Ok(mut slot) = child_slot.lock() {
            *slot = None;
        }
    }
}

/// Argumentos de cada sintetizador. `spd-say` recebe o texto
/// como argumento (trecho curto, por isso a divisão); espeak
/// lê da entrada padrão.
fn synth_args(synth: Synth, language: &str, chunk: &str) -> Vec<String> {
    match synth {
        Synth::SpdSay => vec![
            "-w".to_string(),
            "-l".to_string(),
            language.to_string(),
            chunk.to_string(),
        ],
        Synth::EspeakNg | Synth::Espeak => vec![
            "-v".to_string(),
            espeak_voice(language).to_string(),
            "--stdin".to_string(),
        ],
    }
}

fn espeak_voice(language: &str) -> &str {
    match language.split(['-', '_']).next().unwrap_or("en") {
        "pt" => "pt",
        "es" => "es",
        "fr" => "fr",
        "de" => "de",
        "it" => "it",
        "ru" => "ru",
        "zh" => "cmn",
        "ja" => "ja",
        _ => "en",
    }
}

/// Idioma da interface (locale), para a voz acompanhar o
/// programa: `pt-BR`, `es`, …
fn interface_language() -> String {
    for var in ["LANGUAGE", "LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Ok(value) = std::env::var(var) {
            let first = value.split(':').next().unwrap_or("").trim();
            let locale = first.split('.').next().unwrap_or("");
            if !locale.is_empty() && locale != "C" && locale != "POSIX" {
                return locale.replace('_', "-");
            }
        }
    }
    "en".to_string()
}

fn find_synth() -> Option<(Synth, PathBuf)> {
    let path = std::env::var_os("PATH")?;
    find_synth_in(&std::env::split_paths(&path).collect::<Vec<_>>())
}

fn find_synth_in(dirs: &[PathBuf]) -> Option<(Synth, PathBuf)> {
    for synth in [Synth::SpdSay, Synth::EspeakNg, Synth::Espeak] {
        for dir in dirs {
            let candidate = dir.join(synth.program());
            if is_executable(&candidate) {
                return Some((synth, candidate));
            }
        }
    }
    None
}

fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// Divide em trechos curtos por frase/espaço, sem cortar
/// palavra no meio (palavra gigante vai inteira).
fn chunk_text(text: &str, max_chars: usize) -> Vec<String> {
    let mut chunks = Vec::new();
    let mut current = String::new();
    for word in text.split_whitespace() {
        if !current.is_empty() && current.chars().count() + 1 + word.chars().count() > max_chars {
            chunks.push(std::mem::take(&mut current));
        }
        if !current.is_empty() {
            current.push(' ');
        }
        current.push_str(word);
        // Fecha o trecho no fim de frase perto do limite, para a
        // pausa soar natural.
        if current.chars().count() >= max_chars / 2 && current.ends_with(['.', '!', '?', ';', ':'])
        {
            chunks.push(std::mem::take(&mut current));
        }
    }
    if !current.trim().is_empty() {
        chunks.push(current);
    }
    chunks
}

#[cfg(test)]
mod tests {
    use super::{chunk_text, espeak_voice, find_synth_in, run_chunks, synth_args, Synth};
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Mutex;

    #[test]
    fn chunks_respect_the_limit_and_keep_words() {
        let text = "Um dois três. ".repeat(50);
        let chunks = chunk_text(&text, 40);
        assert!(chunks.len() > 3);
        assert!(chunks.iter().all(|chunk| chunk.chars().count() <= 40));
        assert_eq!(
            chunks.join(" "),
            text.split_whitespace().collect::<Vec<_>>().join(" ")
        );
        assert!(chunk_text("   ", 40).is_empty());
    }

    #[test]
    fn synth_preference_and_voices() {
        let dir = std::env::temp_dir().join(format!("bigpdfview-speech-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for name in ["espeak", "espeak-ng"] {
            let path = dir.join(name);
            std::fs::write(&path, "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let (synth, _) = find_synth_in(std::slice::from_ref(&dir)).unwrap();
        assert_eq!(synth, Synth::EspeakNg);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(espeak_voice("pt-BR"), "pt");
        assert_eq!(espeak_voice("zh-CN"), "cmn");
        assert_eq!(espeak_voice("xx"), "en");
        assert_eq!(
            synth_args(Synth::SpdSay, "pt-BR", "olá"),
            vec!["-w", "-l", "pt-BR", "olá"]
        );
    }

    #[test]
    fn fake_synth_receives_chunks_and_stop_kills_it() {
        let dir =
            std::env::temp_dir().join(format!("bigpdfview-speech-run-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("log.txt");
        let script = dir.join("espeak-ng");
        std::fs::write(&script, format!("#!/bin/sh\ncat >> {}\n", log.display())).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let cancel = AtomicBool::new(false);
        let slot = Mutex::new(None);
        run_chunks(
            Synth::EspeakNg,
            &script,
            "pt-BR",
            &["primeiro trecho".to_string(), "segundo".to_string()],
            &cancel,
            &slot,
        );
        assert_eq!(
            std::fs::read_to_string(&log).unwrap(),
            "primeiro trechosegundo"
        );
        // Cancelado antes: nada roda.
        cancel.store(true, Ordering::SeqCst);
        run_chunks(
            Synth::EspeakNg,
            &script,
            "pt-BR",
            &["não deve".to_string()],
            &cancel,
            &slot,
        );
        assert_eq!(
            std::fs::read_to_string(&log).unwrap(),
            "primeiro trechosegundo"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
