//! Acordar a thread da interface por evento, sem poll nem timer de espera.
//!
//! Quem produz uma resposta em outra thread (serviço Poppler, impressão,
//! descoberta de impressoras) chama o `WakeFn` registrado; ele agenda o
//! tratador na thread principal pelo contexto do GLib. O tratador roda
//! uma vez por acorde e devolve `false` quando não quer mais ser chamado
//! (resposta entregue, diálogo fechado), e aí é removido do registro.
//!
//! O registro mora em `thread_local` porque os tratadores capturam
//! widgets e controladores (`Rc`), que só existem na thread principal.
//! Para as outras threads só atravessa o número do registro.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

/// Função de acorde: pode ser chamada de qualquer thread.
pub type WakeFn = Arc<dyn Fn() + Send + Sync>;

/// Caixa onde a interface guarda o receptor de uma resposta do
/// serviço até o acorde chegar (o receptor é preenchido logo depois
/// de registrar o tratador).
pub type ReplyReceiver<T> = Rc<RefCell<Option<std::sync::mpsc::Receiver<Result<T, String>>>>>;

thread_local! {
    static HANDLERS: RefCell<HashMap<u64, Rc<dyn Fn() -> bool>>> =
        RefCell::new(HashMap::new());
}

static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);

/// Registra um tratador na thread principal e devolve o número dele.
/// O tratador devolve `true` para continuar registrado.
pub fn register(handler: Rc<dyn Fn() -> bool>) -> u64 {
    let token = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
    HANDLERS.with(|handlers| {
        handlers.borrow_mut().insert(token, handler);
    });
    token
}

/// Remove um tratador registrado (aba fechada, diálogo encerrado).
pub fn unregister(token: u64) {
    if token != 0 {
        HANDLERS.with(|handlers| {
            handlers.borrow_mut().remove(&token);
        });
    }
}

/// Acorda o tratador `token` na thread principal. Chamável de qualquer
/// thread; token 0 ou já removido é ignorado em silêncio (a resposta
/// chegou depois de a aba fechar, por exemplo).
pub fn wake(token: u64) {
    if token == 0 {
        return;
    }
    // Sempre assíncrono, mesmo chamando da thread principal:
    // `MainContext::invoke` rodaria o tratador na hora, e quem acorda
    // pode estar segurando o lock da fila do serviço (cancelar
    // miniatura excedente, por exemplo) — o tratador pediria de novo
    // e travaria no mesmo lock.
    gtk4::glib::idle_add_once(move || {
        // Tira o tratador do mapa antes de chamar: ele pode registrar
        // ou remover tratadores (inclusive ele mesmo) sem travar o mapa.
        let handler = HANDLERS.with(|handlers| handlers.borrow_mut().remove(&token));
        if let Some(handler) = handler {
            if handler() {
                HANDLERS.with(|handlers| {
                    // Só recoloca se ninguém registrou outro no lugar.
                    handlers.borrow_mut().entry(token).or_insert(handler);
                });
            }
        }
    });
}

/// O acorde como função compartilhável, para entregar a um serviço.
pub fn wake_fn(token: u64) -> WakeFn {
    Arc::new(move || wake(token))
}
