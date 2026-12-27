// Copyright 2017 Amanieu d'Antras
//
// Licensed under the Apache License, Version 2.0, <LICENSE-APACHE or
// http://apache.org/licenses/LICENSE-2.0> or the MIT license <LICENSE-MIT or
// http://opensource.org/licenses/MIT>, at your option. This file may not be
// copied, modified, or distributed except according to those terms.

#[cfg(not(feature = "nightly"))]
use std::cell::Cell;
use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::sync::{Arc, Mutex};

/// Thread ID manager which allocates thread IDs. It attempts to aggressively
/// reuse thread IDs after their thread and all associated stored values are gone.
struct ThreadIdManager {
    free_from: usize,
    free_list: Option<BinaryHeap<Reverse<usize>>>,
}

impl ThreadIdManager {
    const fn new() -> Self {
        Self {
            free_from: 0,
            free_list: None,
        }
    }

    fn alloc(&mut self) -> usize {
        if let Some(id) = self.free_list.as_mut().and_then(|heap| heap.pop()) {
            id.0
        } else {
            // Each allocated ID is represented by an IdToken or a free-list entry,
            // each requiring at least 2 bytes, so `free_from` cannot overflow.

            let id = self.free_from;
            self.free_from += 1;
            id
        }
    }

    fn free(&mut self, id: usize) {
        self.free_list
            .get_or_insert_with(BinaryHeap::new)
            .push(Reverse(id));
    }
}

static THREAD_ID_MANAGER: Mutex<ThreadIdManager> = Mutex::new(ThreadIdManager::new());

/// Keeps an ID reserved until its thread-local guard and stored values release it.
pub(crate) struct IdToken {
    id: usize,
}

impl IdToken {
    fn new() -> Arc<Self> {
        let id = THREAD_ID_MANAGER.lock().unwrap().alloc();
        Arc::new(Self { id })
    }
}

impl Drop for IdToken {
    fn drop(&mut self) {
        THREAD_ID_MANAGER.lock().unwrap().free(self.id);
    }
}

pub(crate) fn current_token() -> Arc<IdToken> {
    THREAD_GUARD.with(|guard| guard.token.clone())
}

/// Data which is unique to the current thread while it is running.
/// An ID can be reused only after its guard and all associated stored values
/// release their tokens.
#[derive(Clone, Copy)]
pub(crate) struct Thread {
    /// The bucket this thread's local storage will be in.
    pub(crate) bucket: usize,
    /// The index into the bucket this thread's local storage is in.
    pub(crate) index: usize,
}
impl Thread {
    pub(crate) fn new(id: usize) -> Self {
        let bucket = (usize::BITS as usize) - ((id + 1).leading_zeros() as usize) - 1;
        let bucket_size = 1 << bucket;
        let index = id - (bucket_size - 1);

        Self { bucket, index }
    }

    /// The size of the bucket this thread's local storage will be in.
    pub(crate) fn bucket_size(&self) -> usize {
        1 << self.bucket
    }

    /// The thread ID obtained from the thread ID manager.
    #[cfg(test)]
    pub(crate) fn id(&self) -> usize {
        self.index + (self.bucket_size() - 1)
    }
}

cfg_if::cfg_if! {
    if #[cfg(feature = "nightly")] {
        // This is split into 2 thread-local variables so that we can check whether the
        // thread is initialized without having to register a thread-local destructor.
        //
        // This makes the fast path smaller.
        #[thread_local]
        static mut THREAD: Option<Thread> = None;
        thread_local! { static THREAD_GUARD: ThreadGuard = ThreadGuard { token: IdToken::new() }; }

        // Reset the cached ID on thread exit. Stored values may retain its token.
        struct ThreadGuard {
            token: Arc<IdToken>,
        }

        impl Drop for ThreadGuard {
            fn drop(&mut self) {
                // Clear the cached thread ID. Any further accesses to the thread ID
                // will go through get_slow which will either panic or
                // initialize a new ThreadGuard.
                // SAFETY: THREAD is thread-local and only accessed by this thread.
                unsafe {
                    THREAD = None;
                }
                // The token is released after this method returns. Stored values
                // keep it alive across any later application TLS destructors.
            }
        }

        /// Returns a thread ID for the current thread, **not** allocating one if needed.
        /// This avoids registering a thread-local destructor.
        #[inline]
        pub(crate) fn try_get() -> Option<Thread> {
            // SAFETY: THREAD is thread-local and only accessed by this thread.
            unsafe { THREAD }
        }

        /// Returns a thread ID for the current thread, allocating one if needed.
        #[inline]
        pub(crate) fn get() -> Thread {
            // SAFETY: THREAD is thread-local and only accessed by this thread.
            if let Some(thread) = unsafe { THREAD } {
                thread
            } else {
                get_slow()
            }
        }

        /// Out-of-line slow path for allocating a thread ID.
        #[cold]
         fn get_slow() -> Thread {
            THREAD_GUARD.with(|guard| {
                let new = Thread::new(guard.token.id);
                // SAFETY: THREAD is thread-local and only accessed by this thread.
                unsafe {
                    THREAD = Some(new);
                }
                new
            })
        }
    } else {
        // This is split into 2 thread-local variables so that we can check whether the
        // thread is initialized without having to register a thread-local destructor.
        //
        // This makes the fast path smaller.
        thread_local! { static THREAD: Cell<Option<Thread>> = const { Cell::new(None) }; }
        thread_local! { static THREAD_GUARD: ThreadGuard = ThreadGuard { token: IdToken::new() }; }

        // Reset the cached ID on thread exit. Stored values may retain its token.
        struct ThreadGuard {
            token: Arc<IdToken>,
        }

        impl Drop for ThreadGuard {
            fn drop(&mut self) {
                // Clear the cached thread ID. Any further accesses to the thread ID
                // will go through get_slow which will either panic or
                // initialize a new ThreadGuard.
                let _ = THREAD.try_with(|thread| thread.set(None));
                // The token is released after this method returns. Stored values
                // keep it alive across any later application TLS destructors.
            }
        }

        /// Returns a thread ID for the current thread, **not** allocating one if needed.
        /// This avoids registering a thread-local destructor.
        #[inline]
        pub(crate) fn try_get() -> Option<Thread> {
            THREAD.with(|thread| thread.get())
        }

        /// Returns a thread ID for the current thread, allocating one if needed.
        #[inline]
        pub(crate) fn get() -> Thread {
            THREAD.with(|thread| {
                if let Some(thread) = thread.get() {
                    thread
                } else {
                    get_slow(thread)
                }
            })
        }

        /// Out-of-line slow path for allocating a thread ID.
        #[cold]
        fn get_slow(thread: &Cell<Option<Thread>>) -> Thread {
            THREAD_GUARD.with(|guard| {
                let new = Thread::new(guard.token.id);
                thread.set(Some(new));
                new
            })
        }
    }
}

#[test]
fn test_thread() {
    let thread = Thread::new(0);
    assert_eq!(thread.id(), 0);
    assert_eq!(thread.bucket, 0);
    assert_eq!(thread.bucket_size(), 1);
    assert_eq!(thread.index, 0);

    let thread = Thread::new(1);
    assert_eq!(thread.id(), 1);
    assert_eq!(thread.bucket, 1);
    assert_eq!(thread.bucket_size(), 2);
    assert_eq!(thread.index, 0);

    let thread = Thread::new(2);
    assert_eq!(thread.id(), 2);
    assert_eq!(thread.bucket, 1);
    assert_eq!(thread.bucket_size(), 2);
    assert_eq!(thread.index, 1);

    let thread = Thread::new(3);
    assert_eq!(thread.id(), 3);
    assert_eq!(thread.bucket, 2);
    assert_eq!(thread.bucket_size(), 4);
    assert_eq!(thread.index, 0);

    let thread = Thread::new(19);
    assert_eq!(thread.id(), 19);
    assert_eq!(thread.bucket, 4);
    assert_eq!(thread.bucket_size(), 16);
    assert_eq!(thread.index, 4);
}
