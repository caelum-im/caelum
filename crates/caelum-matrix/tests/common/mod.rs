// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! A Matrix backend the live tests drive as the app would.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use async_channel::Receiver;
use caelum_core::{
    AccountHandle, AccountId, BackendCommand, BackendEvent, LoginRequest, Protocol, StartMode,
    Storage, account_channels,
};

/// How long one step of a test may take.
pub const STEP: Duration = Duration::from_secs(60);

/// A Matrix backend running one account.
pub struct Anemo {
    pub events: Receiver<(AccountId, BackendEvent)>,
    pub handle: AccountHandle,
    pub task: tokio::task::JoinHandle<()>,
}

/// A sign-in with nothing filled in but the user and the server.
pub fn login(server: &str, user: &str) -> LoginRequest {
    LoginRequest {
        protocol: Protocol::Matrix,
        user: user.into(),
        server: server.into(),
        password: String::new(),
        browser: false,
        code: false,
        qr: false,
        register: false,
        token: None,
    }
}

impl Anemo {
    /// Starts an account whose data is in `dir`.
    pub fn start(dir: &Path, account: AccountId, mode: StartMode, can_scan_qr: bool) -> Self {
        Self::start_with(dir, account, mode, |ctx| {
            ctx.can_scan_qr = Arc::new(can_scan_qr.into())
        })
    }

    /// The same, on a device that `set_up` says more of.
    pub fn start_with(
        dir: &Path,
        account: AccountId,
        mode: StartMode,
        set_up: impl FnOnce(&mut caelum_core::BackendContext),
    ) -> Self {
        let storage = Storage::new(dir, false).unwrap();
        let (tx, events) = async_channel::unbounded();
        let (handle, mut ctx) = account_channels(account, mode, tx, storage);
        set_up(&mut ctx);
        let task = tokio::spawn(caelum_matrix::run(ctx));
        Self {
            events,
            handle,
            task,
        }
    }

    /// Waits for the first event `want` accepts and returns its value.
    /// Sign-in failures and errors fail the test unless `want` accepts them.
    pub async fn expect<T>(
        &self,
        what: &str,
        mut want: impl FnMut(&BackendEvent) -> Option<T>,
    ) -> T {
        let mut seen = Vec::new();
        let found = tokio::time::timeout(STEP, async {
            loop {
                let (_, event) = self.events.recv().await.expect("backend ended");
                // An expected error is wanted before it counts as a failure.
                if let Some(value) = want(&event) {
                    return value;
                }
                if let BackendEvent::LoginFailed(reason) | BackendEvent::Error(reason) = &event {
                    panic!("{what}: backend reported {reason:?}");
                }
                seen.push(format!("{event:?}").chars().take(600).collect::<String>());
            }
        })
        .await;
        match found {
            Ok(value) => value,
            Err(_) => panic!("timed out waiting for {what}; saw {seen:#?}"),
        }
    }

    pub async fn stop(self) {
        self.handle.send(BackendCommand::Shutdown);
        tokio::time::timeout(STEP, self.task)
            .await
            .expect("backend did not stop")
            .unwrap();
    }
}

/// Reads a QR code from its modules, as a camera would from the screen.
#[allow(dead_code)] // Not every test program scans codes.
pub fn read_qr(width: usize, modules: &[bool]) -> Vec<u8> {
    const SCALE: usize = 4;
    const QUIET: usize = 4;
    let side = (width + 2 * QUIET) * SCALE;
    let mut image = rqrr::PreparedImage::prepare_from_bitmap(side, side, |x, y| {
        let (x, y) = (x / SCALE, y / SCALE);
        (QUIET..width + QUIET).contains(&x)
            && (QUIET..width + QUIET).contains(&y)
            && modules[(y - QUIET) * width + (x - QUIET)]
    });
    let grids = image.detect_grids();
    assert_eq!(grids.len(), 1, "one QR code");
    let mut bytes = Vec::new();
    grids[0].decode_to(&mut bytes).expect("a readable QR code");
    bytes
}
