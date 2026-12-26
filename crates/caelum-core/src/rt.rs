// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The async runtime backends run on: tokio's on native platforms, the
//! browser's event loop on the web.
//!
//! The browser has one thread and no tokio reactor, so tasks there run
//! through `wasm-bindgen-futures` and timers through `setTimeout`. Backends
//! use this module in place of `tokio::spawn` and `tokio::time`; the rest of
//! tokio they use (`sync`, `select!`) works in both.

/// `Send` on native platforms, where tasks move between threads. Nothing in
/// the browser, whose futures (matrix-sdk's among them) stay on its thread.
#[cfg(not(target_family = "wasm"))]
pub trait MaybeSend: Send {}
#[cfg(not(target_family = "wasm"))]
impl<T: Send + ?Sized> MaybeSend for T {}

/// `Send` on native platforms, where tasks move between threads. Nothing in
/// the browser, whose futures (matrix-sdk's among them) stay on its thread.
#[cfg(target_family = "wasm")]
pub trait MaybeSend {}
#[cfg(target_family = "wasm")]
impl<T: ?Sized> MaybeSend for T {}

#[cfg(not(target_family = "wasm"))]
pub use tokio::task::{JoinError, JoinHandle, JoinSet, spawn};

/// Runs blocking work, such as file writes, off the async threads. The
/// browser has none to spare; there it runs at once.
pub async fn spawn_blocking<F, T>(work: F) -> T
where
    F: FnOnce() -> T + MaybeSend + 'static,
    T: MaybeSend + 'static,
{
    #[cfg(not(target_family = "wasm"))]
    {
        match tokio::task::spawn_blocking(work).await {
            Ok(value) => value,
            Err(e) => std::panic::resume_unwind(e.into_panic()),
        }
    }
    #[cfg(target_family = "wasm")]
    {
        work()
    }
}

/// Lets other tasks run before this one continues.
pub async fn yield_now() {
    #[cfg(not(target_family = "wasm"))]
    tokio::task::yield_now().await;
    #[cfg(target_family = "wasm")]
    {
        let mut yielded = false;
        std::future::poll_fn(|cx| {
            if yielded {
                std::task::Poll::Ready(())
            } else {
                yielded = true;
                cx.waker().wake_by_ref();
                std::task::Poll::Pending
            }
        })
        .await
    }
}

#[cfg(target_family = "wasm")]
pub use web::{JoinError, JoinHandle, JoinSet, spawn};

#[cfg(target_family = "wasm")]
mod web {
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::task::{Context, Poll};

    use futures_util::future::{AbortHandle, Abortable};
    use tokio::sync::oneshot;

    /// Why a task gave no result: it was aborted. The browser build
    /// aborts on panic, so a task never ends by panicking.
    #[derive(Debug)]
    pub struct JoinError(());

    impl JoinError {
        pub fn is_panic(&self) -> bool {
            false
        }

        pub fn is_cancelled(&self) -> bool {
            true
        }
    }

    impl std::fmt::Display for JoinError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("task was cancelled")
        }
    }

    impl std::error::Error for JoinError {}

    /// A spawned task, as tokio's `JoinHandle`: awaiting it gives its
    /// result, and dropping it leaves it running.
    pub struct JoinHandle<T> {
        result: oneshot::Receiver<T>,
        abort: AbortHandle,
        finished: Arc<AtomicBool>,
    }

    impl<T> JoinHandle<T> {
        pub fn abort(&self) {
            self.abort.abort();
        }

        pub fn is_finished(&self) -> bool {
            self.finished.load(Ordering::Acquire) || self.abort.is_aborted()
        }
    }

    impl<T> Future for JoinHandle<T> {
        type Output = Result<T, JoinError>;

        fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
            Pin::new(&mut self.result)
                .poll(cx)
                .map(|result| result.map_err(|_| JoinError(())))
        }
    }

    /// Runs `future` on the browser's event loop.
    pub fn spawn<F>(future: F) -> JoinHandle<F::Output>
    where
        F: Future + 'static,
        F::Output: 'static,
    {
        let (tx, result) = oneshot::channel();
        let (abort, registration) = AbortHandle::new_pair();
        let finished = Arc::new(AtomicBool::new(false));
        let done = finished.clone();
        wasm_bindgen_futures::spawn_local(async move {
            if let Ok(value) = Abortable::new(future, registration).await {
                let _ = tx.send(value);
            }
            done.store(true, Ordering::Release);
        });
        JoinHandle {
            result,
            abort,
            finished,
        }
    }

    /// Tasks that end together, as tokio's `JoinSet`: dropping the set
    /// aborts them.
    pub struct JoinSet<T> {
        tasks: Vec<JoinHandle<T>>,
    }

    impl<T> Default for JoinSet<T> {
        fn default() -> Self {
            Self { tasks: Vec::new() }
        }
    }

    impl<T: 'static> JoinSet<T> {
        pub fn new() -> Self {
            Self::default()
        }

        pub fn spawn<F>(&mut self, future: F)
        where
            F: Future<Output = T> + 'static,
        {
            self.tasks.push(spawn(future));
        }

        /// Forgets one finished task, if any has finished. Its result is
        /// not kept.
        pub fn try_join_next(&mut self) -> Option<Result<(), JoinError>> {
            let index = self.tasks.iter().position(JoinHandle::is_finished)?;
            self.tasks.swap_remove(index);
            Some(Ok(()))
        }

        pub fn abort_all(&mut self) {
            for task in &self.tasks {
                task.abort();
            }
        }

        pub fn is_empty(&self) -> bool {
            self.tasks.is_empty()
        }

        pub fn len(&self) -> usize {
            self.tasks.len()
        }
    }

    impl<T> Drop for JoinSet<T> {
        fn drop(&mut self) {
            for task in &self.tasks {
                task.abort();
            }
        }
    }
}

/// Timers, as `tokio::time` gives them. In the browser they are
/// `wasmtimer`'s, which run on `setTimeout` and are `Send` as tokio's are.
pub mod time {
    #[cfg(not(target_family = "wasm"))]
    pub use tokio::time::{
        Instant, Interval, error::Elapsed, interval, sleep, sleep_until, timeout,
    };

    #[cfg(target_family = "wasm")]
    pub use wasmtimer::{
        std::Instant,
        tokio::{Interval, error::Elapsed, interval, sleep, sleep_until, timeout},
    };
}
