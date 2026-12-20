//! Sessão de abas: quais documentos estavam abertos, na ordem,
//! e qual aba estava ativa — para reabrir tudo como estava.
//!
//! Arquivo `open_tabs.txt` em `~/.local/share/bigpdfview/`,
//! formato simples e legível (uma aba por linha):
//!
//! ```text
//! active=1
//! /home/usuario/documentos/a.pdf
//! /home/usuario/documentos/b.pdf
//! ```
//!
//! `active=none` sem linhas é uma sessão válida e vazia (a pessoa
//! fechou todas as abas): nada reabre, e o último documento não
//! ressuscita pela reserva. Arquivo ausente ou inválido devolve
//! `None` e quem chama usa a reserva antiga (último documento /
//! recente). A escrita é a atômica de sempre
//! (`session::persist_session_file`).
//!
//! Limitação herdada dos outros arquivos de sessão: caminho com
//! quebra de linha ou não-UTF-8 não cabe no formato e fica fora
//! da sessão (a aba abre normalmente; só não é restaurada).

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use crate::session::{persist_session_file, session_storage_dir_for, should_resume_last_document};

pub(crate) const OPEN_TABS_FILE: &str = "open_tabs.txt";

/// Teto de abas restauradas: cada aba é um controlador com
/// abertura validada no serviço; 32 é generoso para o uso real e
/// evita uma sessão gigante (arquivo editado, acúmulo) travar a
/// abertura. Acima disso, restaura a janela de abas em volta da
/// ativa e avisa quantas ficaram de fora.
pub(crate) const MAX_RESTORED_TABS: usize = 32;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct TabSession {
    pub paths: Vec<PathBuf>,
    /// Índice (em `paths`) da aba ativa, se houver.
    pub active: Option<usize>,
}

/// O que dá para restaurar de uma sessão salva.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RestorePlan {
    pub session: TabSession,
    /// Abas que ficaram de fora (arquivo sumiu/não é PDF,
    /// duplicada ou acima do teto): quem chama avisa, sem modal.
    pub skipped: usize,
}

fn encode(session: &TabSession) -> String {
    let active = match session.active {
        Some(index) if index < session.paths.len() => index.to_string(),
        _ => "none".to_string(),
    };
    let mut content = format!("active={active}\n");
    for path in &session.paths {
        content.push_str(&path.to_string_lossy());
        content.push('\n');
    }
    content
}

/// Lê o formato salvo. `None` = arquivo inválido (quem chama cai
/// na reserva); sessão vazia válida devolve `Some` sem caminhos.
fn decode(content: &str) -> Option<TabSession> {
    let mut lines = content.lines();
    let header = lines.next()?.trim();
    let active_value = header.strip_prefix("active=")?;
    let paths: Vec<PathBuf> = lines
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(PathBuf::from)
        .collect();
    let active = match active_value {
        "none" => None,
        value => {
            let index: usize = value.parse().ok()?;
            // Índice fora da lista (arquivo editado): prende na
            // última aba em vez de descartar a sessão inteira.
            (!paths.is_empty()).then(|| index.min(paths.len() - 1))
        }
    };
    Some(TabSession { paths, active })
}

/// Prepara para salvar: caminho canônico quando dá (a mesma aba
/// aberta por grafias diferentes não duplica), fora o que não
/// cabe no formato, duplicadas removidas mantendo a ordem e a
/// ativa apontando para a aba certa.
fn normalize_for_save(paths: Vec<PathBuf>, active: Option<usize>) -> TabSession {
    let active_path = active.and_then(|index| paths.get(index).cloned());
    let mut unique: Vec<PathBuf> = Vec::new();
    for path in paths {
        let canonical = path.canonicalize().unwrap_or(path);
        let text = canonical.to_str().unwrap_or_default();
        if text.trim().is_empty() || text.contains(['\n', '\r']) {
            continue;
        }
        if !unique.contains(&canonical) {
            unique.push(canonical);
        }
    }
    let active = active_path.and_then(|path| {
        let canonical = path.canonicalize().unwrap_or(path);
        unique.iter().position(|candidate| *candidate == canonical)
    });
    TabSession {
        paths: unique,
        active,
    }
}

/// Filtra a sessão salva para o que existe e cabe: arquivo que
/// sumiu ou deixou de ser PDF pula sem travar as outras abas, e
/// a ativa cai na sobrevivente mais próxima (a dela, senão a
/// anterior, senão a primeira).
pub(crate) fn restorable_tabs(
    session: TabSession,
    is_restorable: impl Fn(&Path) -> bool,
) -> RestorePlan {
    let total = session.paths.len();
    let active_path = session
        .active
        .and_then(|index| session.paths.get(index).cloned());
    let mut kept: Vec<PathBuf> = Vec::new();
    for path in &session.paths {
        let canonical = path.canonicalize().unwrap_or_else(|_| path.clone());
        if is_restorable(path) && !kept.contains(&canonical) {
            kept.push(canonical);
        }
    }
    // Ativa: a dela se sobreviveu; senão a última sobrevivente
    // antes dela na ordem original; senão a primeira.
    let mut active = active_path.as_ref().and_then(|path| {
        let canonical = path.canonicalize().unwrap_or_else(|_| path.clone());
        kept.iter().position(|candidate| *candidate == canonical)
    });
    if active.is_none() {
        if let Some(active_index) = session.active {
            active = session.paths[..active_index.min(total)]
                .iter()
                .rev()
                .find_map(|path| {
                    let canonical = path.canonicalize().unwrap_or_else(|_| path.clone());
                    kept.iter().position(|candidate| *candidate == canonical)
                });
        }
    }
    let active = active.or_else(|| (!kept.is_empty()).then_some(0));

    // Teto: janela de abas em volta da ativa, preferindo as
    // primeiras quando a ativa está no começo.
    let (paths, active) = if kept.len() > MAX_RESTORED_TABS {
        let active = active.unwrap_or(0);
        let start = active.min(kept.len() - MAX_RESTORED_TABS);
        (
            kept[start..start + MAX_RESTORED_TABS].to_vec(),
            Some(active - start),
        )
    } else {
        (kept, active)
    };
    RestorePlan {
        skipped: total - paths.len(),
        session: TabSession { paths, active },
    }
}

fn open_tabs_file_for_home(home: &Path) -> PathBuf {
    session_storage_dir_for(home).join(OPEN_TABS_FILE)
}

pub(crate) fn remember_open_tabs_for_home(home: &Path, paths: Vec<PathBuf>, active: Option<usize>) {
    let session = normalize_for_save(paths, active);
    persist_session_file(&open_tabs_file_for_home(home), encode(&session).as_bytes());
}

/// Grava a sessão atual das abas. Com a retomada desligada nas
/// Configurações, não grava nada — religar meses depois não pode
/// ressuscitar abas velhas (mesma regra do último documento).
pub(crate) fn remember_open_tabs(paths: Vec<PathBuf>, active: Option<usize>) {
    if !should_resume_last_document() {
        return;
    }
    let home = env::var("HOME").unwrap_or_else(|_| ".".to_string());
    remember_open_tabs_for_home(Path::new(&home), paths, active);
}

pub(crate) fn load_tab_session_for_home(home: &Path) -> Option<TabSession> {
    let content = fs::read_to_string(open_tabs_file_for_home(home)).ok()?;
    decode(&content)
}

pub(crate) fn load_tab_session() -> Option<TabSession> {
    let home = env::var("HOME").unwrap_or_else(|_| ".".to_string());
    load_tab_session_for_home(Path::new(&home))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_home(tag: &str) -> (PathBuf, PathBuf) {
        let base = std::env::temp_dir().join(format!(
            "bigpdfview-tabsession-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("unix epoch available")
                .as_nanos()
        ));
        let home = base.join("home");
        let _ = fs::create_dir_all(&home);
        (base, home)
    }

    #[test]
    fn session_roundtrip_keeps_order_and_active() {
        let (base, home) = temp_home("roundtrip");
        let docs = home.join("docs");
        let _ = fs::create_dir_all(&docs);
        let mut paths = Vec::new();
        for name in ["a.pdf", "b.pdf", "c.pdf"] {
            let path = docs.join(name);
            let _ = fs::write(&path, b"pdf");
            paths.push(path.canonicalize().expect("canonical"));
        }
        remember_open_tabs_for_home(&home, paths.clone(), Some(1));
        let loaded = load_tab_session_for_home(&home).expect("session should load");
        assert_eq!(loaded.paths, paths);
        assert_eq!(loaded.active, Some(1));

        // Fechar uma aba e salvar de novo remove ela da sessão.
        remember_open_tabs_for_home(&home, vec![paths[0].clone(), paths[2].clone()], Some(1));
        let loaded = load_tab_session_for_home(&home).expect("session should load");
        assert_eq!(loaded.paths, vec![paths[0].clone(), paths[2].clone()]);
        assert_eq!(loaded.active, Some(1));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn empty_session_is_valid_and_missing_file_is_not() {
        let (base, home) = temp_home("empty");
        // Sem arquivo: reserva antiga decide.
        assert_eq!(load_tab_session_for_home(&home), None);
        // Fechou todas as abas: sessão vazia válida, nada reabre.
        remember_open_tabs_for_home(&home, Vec::new(), None);
        assert_eq!(
            load_tab_session_for_home(&home),
            Some(TabSession::default())
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn invalid_session_file_falls_back() {
        assert_eq!(decode(""), None);
        assert_eq!(decode("lixo qualquer\n/home/a.pdf\n"), None);
        assert_eq!(decode("active=banana\n/home/a.pdf\n"), None);
        // Ativa fora da lista prende na última, sem perder a sessão.
        let session = decode("active=9\n/home/a.pdf\n/home/b.pdf\n").expect("valid");
        assert_eq!(session.active, Some(1));
        assert_eq!(session.paths.len(), 2);
    }

    #[test]
    fn missing_files_are_skipped_and_active_falls_to_neighbour() {
        let session = TabSession {
            paths: vec![
                PathBuf::from("/docs/a.pdf"),
                PathBuf::from("/docs/sumiu.pdf"),
                PathBuf::from("/docs/c.pdf"),
            ],
            active: Some(1),
        };
        let plan = restorable_tabs(session, |path| {
            path.file_name().is_some_and(|name| name != "sumiu.pdf")
        });
        assert_eq!(plan.skipped, 1);
        assert_eq!(
            plan.session.paths,
            vec![PathBuf::from("/docs/a.pdf"), PathBuf::from("/docs/c.pdf")]
        );
        // A ativa sumiu: cai na anterior sobrevivente.
        assert_eq!(plan.session.active, Some(0));
    }

    #[test]
    fn duplicates_collapse_and_cap_keeps_active() {
        let mut paths: Vec<PathBuf> = (0..40)
            .map(|index| PathBuf::from(format!("/docs/{index}.pdf")))
            .collect();
        paths.push(paths[3].clone());
        let plan = restorable_tabs(
            TabSession {
                paths,
                active: Some(39),
            },
            |_| true,
        );
        assert_eq!(plan.session.paths.len(), MAX_RESTORED_TABS);
        assert_eq!(plan.skipped, 41 - MAX_RESTORED_TABS);
        let active = plan.session.active.expect("active kept");
        assert_eq!(plan.session.paths[active], PathBuf::from("/docs/39.pdf"));
    }
}
