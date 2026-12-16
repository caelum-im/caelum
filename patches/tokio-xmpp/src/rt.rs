// Copyright (c) 2026 Conflux contributors
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at http://mozilla.org/MPL/2.0/.

//! Conflux patch: tasks and timers that also run in the browser
//! (`wasm32-unknown-unknown`), where tokio has no runtime. There, tasks run
//! on the browser's event loop and timers are `wasmtimer`'s, which are
//! `Send` like tokio's.

#[cfg(not(target_family = "wasm"))]
pub(crate) use tokio::{spawn, task::JoinHandle, time};

#[cfg(target_family = "wasm")]
pub(crate) mod time {
    pub(crate) use wasmtimer::{
        std::Instant,
        tokio::{sleep, sleep_until, timeout, timeout_at, Sleep},
    };
}

#[cfg(target_family = "wasm")]
pub(crate) use web::{spawn, JoinHandle};

#[cfg(target_family = "wasm")]
mod web {
    use core::future::Future;
    use core::pin::Pin;
    use core::task::{Context, Poll};

    use tokio::sync::oneshot;

    /// A task's result, as tokio's `JoinHandle` gives it.
    #[derive(Debug)]
    pub(crate) struct JoinHandle<T>(oneshot::Receiver<T>);

    impl<T> Future for JoinHandle<T> {
        type Output = Result<T, oneshot::error::RecvError>;

        fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
            Pin::new(&mut self.0).poll(cx)
        }
    }

    /// Runs `future` on the browser's event loop.
    pub(crate) fn spawn<F>(future: F) -> JoinHandle<F::Output>
    where
        F: Future + 'static,
        F::Output: 'static,
    {
        let (tx, rx) = oneshot::channel();
        wasm_bindgen_futures::spawn_local(async move {
            let _ = tx.send(future.await);
        });
        JoinHandle(rx)
    }
}
