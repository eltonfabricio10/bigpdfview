//! Ler a seleção em voz alta com a voz natural Piper baixada
//! na primeira vez (ver `voice`/`voice_download`). Sem voz
//! robótica: se o motor ou a voz do idioma ainda não foram
//! baixados, o programa pergunta antes de baixar e, se a
//! pessoa recusar, nada acontece. A síntese roda fora da
//! thread da interface, em trechos, gerando um WAV temporário
//! privado por trecho e tocando com o tocador do sistema
//! (`pw-play`, `paplay`, `aplay` ou `ffplay`). Parar (menu,
//! Esc, trocar de documento) mata síntese e tocador, sem
//! processo órfão.

use crate::app::ViewerController;
use crate::i18n::tr;
use crate::voice::{self, Voice};
use gtk4 as gtk;
use gtk4::prelude::*;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Leitura em andamento numa aba: cancelar mata o processo
/// atual (síntese ou tocador) e impede o próximo trecho.
pub(crate) struct SpeechHandle {
    cancel: Arc<AtomicBool>,
    child: Arc<Mutex<Option<Child>>>,
    finished: Arc<AtomicBool>,
    failed: Arc<AtomicBool>,
}

impl SpeechHandle {
    pub(crate) fn stop(&self) {
        self.cancel.store(true, Ordering::SeqCst);
        kill_child(&self.child);
    }
}

fn kill_child(slot: &Mutex<Option<Child>>) {
    if let Ok(mut slot) = slot.lock() {
        if let Some(child) = slot.as_mut() {
            let _ = child.kill();
        }
    }
}

/// Menu Seleção → Ler seleção em voz alta. Clicar de novo (ou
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
/// seleção, igual a copiar). Sem motor/voz baixados, oferece o
/// download e só lê depois que ele termina; recusar não lê
/// nada — e nunca cai numa voz robótica.
pub(crate) fn speak(controller: &Rc<ViewerController>, text: &str) {
    let settings = crate::session::current_app_settings();
    let Some(voice) = voice::resolve_voice(&settings.speech_voice, crate::i18n::current_language())
    else {
        controller.show_error_dialog(
            &tr("Read selection aloud"),
            &tr("The natural voice is not available yet for Japanese or Chinese. You can choose another voice language in Settings, in the Read aloud section."),
        );
        return;
    };
    let Some(root) = voice::voice_root() else {
        controller.show_error_dialog(
            &tr("Read selection aloud"),
            &tr("The natural voice could not be saved because the user folder (HOME) was not found."),
        );
        return;
    };
    let (python, python_minor) = match voice::system_python() {
        Ok(pair) => pair,
        Err(message) => {
            controller.show_error_dialog(&tr("Read selection aloud"), &message);
            return;
        }
    };
    if voice::engine_installed_for(&root, python_minor) && voice::voice_installed(&root, voice) {
        start_reading(controller, text, &root, voice, python);
        return;
    }
    // Falta baixar: pergunta (tamanho/origem/licença no diálogo)
    // e guarda a seleção esperando; ao terminar, lê.
    let text = text.to_string();
    let weak = Rc::downgrade(controller);
    crate::voice_download::confirm_and_download(
        controller.chrome.window.upcast_ref::<gtk::Widget>(),
        voice,
        Rc::new(move |outcome| {
            let Some(controller) = weak.upgrade() else {
                return;
            };
            match outcome {
                crate::voice_download::DownloadOutcome::Done => {
                    if let (Some(root), Ok((python, _))) =
                        (voice::voice_root(), voice::system_python())
                    {
                        start_reading(&controller, &text, &root, voice, python);
                    }
                }
                crate::voice_download::DownloadOutcome::Cancelled => {
                    controller.show_status(&tr(
                        "Reading aloud was not started because the natural voice was not downloaded.",
                    ));
                }
                crate::voice_download::DownloadOutcome::Failed => {}
            }
        }),
    );
}

fn start_reading(
    controller: &Rc<ViewerController>,
    text: &str,
    root: &Path,
    voice: &'static Voice,
    python: PathBuf,
) {
    let Some(player) = find_player() else {
        controller.show_error_dialog(
            &tr("Read selection aloud"),
            &tr("No program to play the voice was found. Install pipewire (pw-play), alsa-utils (aplay) or ffmpeg (ffplay), then try again."),
        );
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
        failed: Arc::new(AtomicBool::new(false)),
    };
    let cancel = handle.cancel.clone();
    let child_slot = handle.child.clone();
    let finished = handle.finished.clone();
    let failed = handle.failed.clone();
    let engine = voice::engine_dir(root);
    let model = voice::voice_model_path(root, voice);
    if let Some(previous) = controller.runtime.daily.borrow_mut().speech.replace(handle) {
        previous.stop();
    }
    std::thread::spawn(move || {
        let ok = run_chunks(
            &python,
            &engine,
            &model,
            &player,
            &chunks,
            &cancel,
            &child_slot,
        );
        if !ok && !cancel.load(Ordering::SeqCst) {
            failed.store(true, Ordering::SeqCst);
        }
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
        let state = controller.runtime.daily.borrow().speech.as_ref().map(|h| {
            (
                h.finished.load(Ordering::SeqCst),
                h.failed.load(Ordering::SeqCst),
            )
        });
        match state {
            Some((true, failed)) => {
                controller.runtime.daily.borrow_mut().speech = None;
                if failed {
                    controller.show_error_dialog(
                        &tr("Read selection aloud"),
                        &tr("The natural voice could not read the selection. If Python was updated, download the voice engine again in Settings, in the Read aloud section."),
                    );
                } else {
                    controller.show_status(&tr("Reading finished."));
                }
                gtk::glib::ControlFlow::Break
            }
            Some(_) => gtk::glib::ControlFlow::Continue,
            None => gtk::glib::ControlFlow::Break,
        }
    });
}

/// Sintetiza e toca trecho a trecho. `false` se algo falhou
/// (o cancelamento também devolve `false`, mas quem chama
/// confere a bandeira antes de avisar erro).
fn run_chunks(
    python: &Path,
    engine: &Path,
    model: &Path,
    player: &Player,
    chunks: &[String],
    cancel: &AtomicBool,
    child_slot: &Mutex<Option<Child>>,
) -> bool {
    // WAV temporário privado por trecho, numa pasta privada que
    // some no fim — texto do documento não fica no disco.
    let Ok(temp) = crate::temp_file::PrivateTempDir::create("bigpdfview-voice-") else {
        return false;
    };
    for (index, chunk) in chunks.iter().enumerate() {
        if cancel.load(Ordering::SeqCst) {
            return false;
        }
        let wav = temp.path().join(format!("trecho-{index}.wav"));
        // Reserva o arquivo privado (0600) antes de o Piper
        // escrever nele.
        let Ok((reserved, file)) =
            crate::temp_file::create_private_temp(temp.path(), "trecho-", ".wav")
        else {
            return false;
        };
        drop(file);
        let _ = std::fs::remove_file(&wav);
        let wav = reserved;
        let mut synth = Command::new(python);
        synth
            .args(["-m", "piper_tts", "-m"])
            .arg(model)
            .arg("-f")
            .arg(&wav)
            .arg("--")
            .arg(chunk)
            .env("PYTHONPATH", engine)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if !run_child(synth, cancel, child_slot) {
            return false;
        }
        if cancel.load(Ordering::SeqCst) {
            return false;
        }
        let mut play = Command::new(&player.program);
        play.args(player_args(player.kind, &wav))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if !run_child(play, cancel, child_slot) {
            return false;
        }
        let _ = std::fs::remove_file(&wav);
    }
    true
}

/// Roda um processo filho esperando fora do cadeado, para o
/// parar conseguir matar. `true` só com saída de sucesso.
fn run_child(mut command: Command, cancel: &AtomicBool, child_slot: &Mutex<Option<Child>>) -> bool {
    if cancel.load(Ordering::SeqCst) {
        return false;
    }
    let Ok(child) = command.spawn() else {
        return false;
    };
    if let Ok(mut slot) = child_slot.lock() {
        *slot = Some(child);
    }
    // Cancelou entre o spawn e o registro: mata já.
    if cancel.load(Ordering::SeqCst) {
        kill_child(child_slot);
    }
    let success = loop {
        let done = match child_slot.lock() {
            Ok(mut slot) => match slot.as_mut() {
                Some(child) => match child.try_wait() {
                    Ok(Some(status)) => Some(status.success()),
                    Ok(None) => None,
                    Err(_) => Some(false),
                },
                None => Some(false),
            },
            Err(_) => Some(false),
        };
        match done {
            Some(success) => break success,
            None => std::thread::sleep(Duration::from_millis(60)),
        }
    };
    if let Ok(mut slot) = child_slot.lock() {
        *slot = None;
    }
    success && !cancel.load(Ordering::SeqCst)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum PlayerKind {
    PwPlay,
    Paplay,
    Aplay,
    Ffplay,
}

struct Player {
    kind: PlayerKind,
    program: PathBuf,
}

fn find_player() -> Option<Player> {
    for (kind, name) in [
        (PlayerKind::PwPlay, "pw-play"),
        (PlayerKind::Paplay, "paplay"),
        (PlayerKind::Aplay, "aplay"),
        (PlayerKind::Ffplay, "ffplay"),
    ] {
        if let Some(program) = voice::find_program(name) {
            return Some(Player { kind, program });
        }
    }
    None
}

fn player_args(kind: PlayerKind, wav: &Path) -> Vec<std::ffi::OsString> {
    match kind {
        PlayerKind::Ffplay => vec![
            "-nodisp".into(),
            "-autoexit".into(),
            "-loglevel".into(),
            "quiet".into(),
            wav.as_os_str().to_os_string(),
        ],
        _ => vec![wav.as_os_str().to_os_string()],
    }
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
    use super::{chunk_text, player_args, run_chunks, Player, PlayerKind};
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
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
    fn player_arguments() {
        let wav = Path::new("/tmp/trecho.wav");
        assert_eq!(player_args(PlayerKind::PwPlay, wav).len(), 1);
        let ffplay = player_args(PlayerKind::Ffplay, wav);
        assert!(ffplay.iter().any(|arg| arg == "-autoexit"));
        assert_eq!(ffplay.last().unwrap(), wav.as_os_str());
    }

    /// Motor e tocador falsos: o "python" grava os argumentos e
    /// cria o WAV; o tocador anota o que tocou. Prova a cadeia
    /// síntese → WAV privado → tocador, e que cancelado antes
    /// nada roda.
    #[test]
    fn fake_engine_synthesizes_and_player_plays_each_chunk() {
        let dir = std::env::temp_dir().join(format!("bigpdfview-speech-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let synth_log = dir.join("synth.log");
        let play_log = dir.join("play.log");
        let fake_python = dir.join("python3");
        std::fs::write(
            &fake_python,
            format!(
                "#!/bin/sh\necho \"$PYTHONPATH|$@\" >> {}\nwhile [ \"$1\" != \"-f\" ]; do shift; done\nprintf 'RIFF' > \"$2\"\n",
                synth_log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&fake_python, std::fs::Permissions::from_mode(0o755)).unwrap();
        let fake_player = dir.join("pw-play");
        std::fs::write(
            &fake_player,
            format!("#!/bin/sh\necho \"$1\" >> {}\n", play_log.display()),
        )
        .unwrap();
        std::fs::set_permissions(&fake_player, std::fs::Permissions::from_mode(0o755)).unwrap();
        let player = Player {
            kind: PlayerKind::PwPlay,
            program: fake_player,
        };
        let cancel = AtomicBool::new(false);
        let slot = Mutex::new(None);
        let ok = run_chunks(
            &fake_python,
            Path::new("/motor"),
            Path::new("/voz.onnx"),
            &player,
            &["primeiro trecho".to_string(), "segundo".to_string()],
            &cancel,
            &slot,
        );
        assert!(ok);
        let synth = std::fs::read_to_string(&synth_log).unwrap();
        assert!(
            synth.contains("/motor|-m piper_tts -m /voz.onnx -f "),
            "{synth}"
        );
        assert!(synth.contains("-- primeiro trecho"), "{synth}");
        assert!(synth.contains("-- segundo"), "{synth}");
        assert_eq!(
            std::fs::read_to_string(&play_log).unwrap().lines().count(),
            2
        );
        // Cancelado antes: nada roda.
        cancel.store(true, Ordering::SeqCst);
        assert!(!run_chunks(
            &fake_python,
            Path::new("/motor"),
            Path::new("/voz.onnx"),
            &player,
            &["não deve".to_string()],
            &cancel,
            &slot,
        ));
        assert_eq!(
            std::fs::read_to_string(&play_log).unwrap().lines().count(),
            2
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
