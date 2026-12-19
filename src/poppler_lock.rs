use std::ops::Deref;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

static POPPLER_ACCESS: Mutex<()> = Mutex::new(());

/// How many priority (explicit / visible-page) callers are waiting for
/// the lock right now. Low-priority work (search slices, thumbnails,
/// outline, properties, page sizes, print raster) checks this between
/// slices and yields, so a page the user asked for does not starve
/// behind background work that keeps releasing and re-taking the mutex
/// (measured waits of up to 1.46 s during a document search).
static PRIORITY_WAITERS: AtomicUsize = AtomicUsize::new(0);

/// Takes the global Poppler lock. Poppler-glib is not thread-safe, so
/// every Poppler call in the process goes through this single lock (B1).
///
/// A poisoned lock is recovered with `into_inner()` instead of failing:
/// the panic that poisoned it is already gone, and refusing every later
/// Poppler call would brick the viewer for the rest of the session
/// (B13). Recovery also keeps `find_text_rectangles_in_document_cancellable`
/// from discarding a valid search result when the final lock fails (B36).
pub fn lock() -> MutexGuard<'static, ()> {
    POPPLER_ACCESS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Takes the lock as priority work: the page the user is looking at (or
/// its visible companion). While this call waits, low-priority slices
/// yield instead of re-taking the lock ahead of it.
pub fn lock_priority() -> MutexGuard<'static, ()> {
    PRIORITY_WAITERS.fetch_add(1, Ordering::Relaxed);
    let guard = lock();
    PRIORITY_WAITERS.fetch_sub(1, Ordering::Relaxed);
    guard
}

/// True while a priority caller is waiting for the lock.
pub fn priority_waiting() -> bool {
    PRIORITY_WAITERS.load(Ordering::Relaxed) > 0
}

/// Low-priority gate, called *before* taking the lock for the next
/// slice of background work: if a priority caller is waiting, sleep
/// briefly so it wins the lock instead of this slice. One short sleep
/// is enough — the waiter only needs the scheduler to run it while the
/// lock is free.
pub fn yield_to_priority() {
    if priority_waiting() {
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Takes the lock as low-priority background work: yields first when a
/// priority caller is waiting.
pub fn lock_low_priority() -> MutexGuard<'static, ()> {
    yield_to_priority();
    lock()
}

/// A Poppler `Document` that is always dropped under the global lock.
///
/// The discipline "every Poppler call goes through the lock" used to be
/// a convention, and several sites let the document drop after the
/// guard, so the final `g_object_unref` (and Poppler dispose) could run
/// concurrently with another thread's Poppler call. This type makes
/// the discipline structural: dropping it takes the lock first.
///
/// Callers must not drop it while already holding the lock (the mutex
/// is not re-entrant) — release the guard first, or let declaration
/// order do it (guard declared after the document drops first).
pub struct LockedDocument {
    document: Option<poppler::Document>,
}

impl LockedDocument {
    pub fn new(document: poppler::Document) -> Self {
        Self {
            document: Some(document),
        }
    }
}

impl Deref for LockedDocument {
    type Target = poppler::Document;

    fn deref(&self) -> &Self::Target {
        self.document
            .as_ref()
            .expect("LockedDocument used after drop")
    }
}

impl Drop for LockedDocument {
    fn drop(&mut self) {
        if let Some(document) = self.document.take() {
            let _guard = lock();
            drop(document);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn poisoned_lock_is_recovered_instead_of_failing() {
        let handle = std::thread::spawn(|| {
            let _guard = POPPLER_ACCESS.lock().expect("take the lock to poison it");
            panic!("poison the Poppler lock on purpose");
        });
        assert!(handle.join().is_err(), "the thread should have panicked");
        // The lock must still be acquirable afterwards.
        let _guard = lock();
    }

    #[test]
    fn priority_waiter_is_visible_until_it_takes_the_lock() {
        // Hold the lock, queue a priority waiter behind it, and check
        // the gate low-priority work consults actually sees it.
        let guard = lock();
        let waiter = std::thread::spawn(|| {
            let _guard = lock_priority();
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !priority_waiting() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(priority_waiting(), "priority waiter was not registered");
        drop(guard);
        waiter.join().expect("priority waiter thread");
        assert!(!priority_waiting(), "priority waiter was not cleared");
    }

    #[test]
    fn low_priority_slice_yields_to_a_waiting_priority_caller() {
        // The search-starvation scenario in miniature: a low-priority
        // worker releasing and re-taking the lock in slices must let a
        // waiting priority caller in promptly, not after every slice.
        let (started_tx, started_rx) = std::sync::mpsc::channel::<()>();
        let low = std::thread::spawn(move || {
            for slice in 0..200 {
                let _guard = lock_low_priority();
                if slice == 0 {
                    let _ = started_tx.send(());
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        });
        started_rx.recv().expect("low-priority worker started");
        let started = std::time::Instant::now();
        let _guard = lock_priority();
        let waited = started.elapsed();
        drop(_guard);
        low.join().expect("low-priority worker");
        assert!(
            waited < Duration::from_millis(500),
            "priority caller waited {waited:?} behind low-priority slices"
        );
    }
}
