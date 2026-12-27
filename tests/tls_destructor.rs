#![cfg(miri)]

use std::cell::{Cell, RefCell};
use std::sync::{mpsc, Arc, Barrier};
use std::thread;
use thread_local::ThreadLocal;

static VALUES: ThreadLocal<Cell<u32>> = ThreadLocal::new();

struct OnExit {
    value: &'static Cell<u32>,
    ready: mpsc::Sender<()>,
    gate: Arc<Barrier>,
}

impl Drop for OnExit {
    fn drop(&mut self) {
        self.ready.send(()).unwrap();
        self.gate.wait();
        self.value.set(1);
    }
}

thread_local! {
    static ON_EXIT: RefCell<Option<OnExit>> = const { RefCell::new(None) };
}

#[test]
fn value_reference_in_late_tls_destructor() {
    let gate = Arc::new(Barrier::new(2));
    let (ready_tx, ready_rx) = mpsc::channel();
    let first_gate = gate.clone();
    let first = thread::spawn(move || {
        // Register our destructor before the library registers its ID guard.
        ON_EXIT.with(|_| {});
        let value = VALUES.get_or(|| Cell::new(0));
        ON_EXIT.with(|slot| {
            *slot.borrow_mut() = Some(OnExit {
                value,
                ready: ready_tx,
                gate: first_gate,
            });
        });
    });

    // The library's later-registered guard has already run its destructor when
    // our earlier-registered destructor reaches this send.
    ready_rx.recv().unwrap();
    let second = thread::spawn(move || {
        let value = VALUES.get_or(|| Cell::new(99));
        gate.wait();
        value.set(2);
    });

    first.join().unwrap();
    second.join().unwrap();
}
