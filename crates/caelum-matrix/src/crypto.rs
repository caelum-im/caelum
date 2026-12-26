// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Device verification and recovery: maps matrix-sdk's encryption state to
//! the core model and drives interactive verification flows, by emoji or by
//! a QR code one side scans.

use std::time::Duration;

use caelum_core::{
    DeviceTrust, EncryptionEvent, EventSink, RecoveryStatus, SasEmoji, VerificationStage,
};
use futures_util::StreamExt as _;
use matrix_sdk::encryption::VerificationState;
use matrix_sdk::encryption::recovery::RecoveryState;
use matrix_sdk::encryption::verification::{
    CancelInfo, QrVerification, QrVerificationState, SasState, SasVerification,
    VerificationRequest, VerificationRequestState,
};
use matrix_sdk::ruma::events::key::verification::VerificationMethod;
use matrix_sdk::ruma::events::key::verification::cancel::CancelCode;

/// How long an accepted incoming request waits for the other device to start
/// the emoji exchange before this device starts it.
const START_GRACE: Duration = Duration::from_secs(3);

/// The verification methods this device offers: emojis, showing a QR
/// code, and scanning one where the platform has a camera.
pub fn methods(can_scan: bool) -> Vec<VerificationMethod> {
    let mut methods = vec![
        VerificationMethod::SasV1,
        VerificationMethod::QrCodeShowV1,
        VerificationMethod::ReciprocateV1,
    ];
    if can_scan {
        methods.push(VerificationMethod::QrCodeScanV1);
    }
    methods
}

pub fn device_trust(state: VerificationState) -> DeviceTrust {
    match state {
        VerificationState::Unknown => DeviceTrust::Unknown,
        VerificationState::Verified => DeviceTrust::Verified,
        VerificationState::Unverified => DeviceTrust::Unverified,
    }
}

pub fn recovery_status(state: RecoveryState) -> RecoveryStatus {
    match state {
        RecoveryState::Unknown => RecoveryStatus::Unknown,
        RecoveryState::Enabled => RecoveryStatus::Enabled,
        RecoveryState::Disabled => RecoveryStatus::Disabled,
        RecoveryState::Incomplete => RecoveryStatus::Incomplete,
    }
}

/// Follows one verification request to its end, reporting each stage.
/// `other` names the other side at the start of messages, such as "The
/// other device". `can_scan` says this device can scan a QR code.
pub async fn drive(request: VerificationRequest, events: EventSink, other: String, can_scan: bool) {
    let stage = |stage| events.send(EncryptionEvent::Verification(stage));
    let mut changes = request.changes();
    let mut state = request.state();
    loop {
        log::debug!("verification {}: {state:?}", request.flow_id());
        let mut wait = None;
        match state {
            VerificationRequestState::Created { .. } => {
                stage(VerificationStage::Waiting);
            }
            VerificationRequestState::Requested {
                other_device_data, ..
            } => {
                let device = other_device_data
                    .display_name()
                    .map(str::to_owned)
                    .unwrap_or_else(|| other_device_data.device_id().to_string());
                stage(VerificationStage::Incoming { device });
            }
            VerificationRequestState::Ready { .. } => {
                stage(VerificationStage::Starting);
                // When the other device can scan, show it a QR code: the
                // request moves on to `Transitioned` with it. Either side can
                // still choose emojis instead.
                let qr = match request.generate_qr_code().await {
                    Ok(qr) => qr,
                    Err(e) => {
                        log::warn!("making a verification QR code: {e}");
                        None
                    }
                };
                if qr.is_none() && can_scan && they_show(&request) {
                    // Scanning their code, or emojis: the user chooses.
                    stage(VerificationStage::ScanQr);
                } else if qr.is_none() {
                    if request.we_started() {
                        start_sas(&request).await;
                    } else {
                        // The requesting device usually starts; if it does
                        // not, start here. Simultaneous starts are resolved
                        // by the protocol.
                        wait = Some(START_GRACE);
                    }
                }
            }
            VerificationRequestState::Transitioned { verification, .. } => {
                // Keep watching the request: when both devices start an emoji
                // exchange at once, the protocol keeps one of them, and a QR
                // code gives way to emojis; either way the request moves to a
                // new `Transitioned` state.
                let flow = if let Some(sas) = verification.clone().sas() {
                    futures_util::future::Either::Left(drive_sas(sas, &events, &other))
                } else if let Some(qr) = verification.qr() {
                    let scan = can_scan && they_show(&request);
                    futures_util::future::Either::Right(drive_qr(qr, &events, &other, scan))
                } else {
                    let _ = request.cancel().await;
                    stage(VerificationStage::Cancelled(format!(
                        "{other} chose a method Anemo does not support. Choose emoji \
                         verification there."
                    )));
                    return;
                };
                tokio::select! {
                    () = flow => return,
                    next = changes.next() => match next {
                        Some(next) => {
                            state = next;
                            continue;
                        }
                        None => return,
                    },
                }
            }
            VerificationRequestState::Done => {
                stage(VerificationStage::Done);
                return;
            }
            VerificationRequestState::Cancelled(info) => {
                stage(VerificationStage::Cancelled(cancel_text(&info, &other)));
                return;
            }
        }
        let next = match wait {
            Some(grace) => match caelum_core::rt::time::timeout(grace, changes.next()).await {
                Ok(next) => next,
                Err(_) => {
                    start_sas(&request).await;
                    changes.next().await
                }
            },
            None => changes.next().await,
        };
        match next {
            Some(next) => state = next,
            None => return,
        }
    }
}

/// Whether the other side of the request shows a QR code to scan.
fn they_show(request: &VerificationRequest) -> bool {
    request
        .their_supported_methods()
        .is_some_and(|methods| methods.contains(&VerificationMethod::QrCodeShowV1))
}

/// Shows the QR code until the other device scans it, then asks the user
/// to confirm that it shows the scan worked. When this device scanned the
/// other's code instead, waits for the other side to confirm. `scan` says
/// the user may scan the other's code instead of showing this one.
async fn drive_qr(qr: QrVerification, events: &EventSink, other: &str, scan: bool) {
    let stage = |stage| events.send(EncryptionEvent::Verification(stage));
    let mut changes = qr.changes();
    let mut state = qr.state();
    loop {
        log::debug!("QR verification: {state:?}");
        match state {
            QrVerificationState::Started => match qr.to_qr_code() {
                Ok(code) => {
                    stage(VerificationStage::ShowQr {
                        width: code.width(),
                        modules: code
                            .to_colors()
                            .into_iter()
                            .map(|c| c.select(true, false))
                            .collect(),
                        scan,
                    });
                }
                Err(e) => {
                    log::warn!("drawing the verification QR code: {e}");
                    let _ = qr.cancel().await;
                }
            },
            QrVerificationState::Scanned => {
                stage(VerificationStage::QrScanned);
            }
            QrVerificationState::Done { .. } => {
                stage(VerificationStage::Done);
                return;
            }
            QrVerificationState::Cancelled(info) => {
                stage(VerificationStage::Cancelled(cancel_text(&info, other)));
                return;
            }
            QrVerificationState::Confirmed => {
                stage(VerificationStage::QrConfirmed);
            }
            // This device scanned the other's code.
            QrVerificationState::Reciprocated => {
                stage(VerificationStage::ScannedTheirs);
            }
        }
        match changes.next().await {
            Some(next) => state = next,
            None => return,
        }
    }
}

pub async fn start_sas(request: &VerificationRequest) {
    match request.start_sas().await {
        Ok(Some(_)) => {}
        Ok(None) => log::warn!("emoji verification could not start: {:?}", request.state()),
        Err(e) => log::warn!("starting emoji verification: {e}"),
    }
}

async fn drive_sas(sas: SasVerification, events: &EventSink, other: &str) {
    let stage = |stage| events.send(EncryptionEvent::Verification(stage));
    let mut changes = sas.changes();
    let mut state = sas.state();
    loop {
        log::debug!("emoji verification: {state:?}");
        match state {
            // `Started` means the other device sent the start; when this one
            // does, the state is `Created`. (`we_started()` reports who sent
            // the request, not the start, so it cannot tell these apart.)
            SasState::Started { .. } => {
                if let Err(e) = sas.accept().await {
                    log::warn!("accepting emoji verification: {e}");
                }
            }
            SasState::KeysExchanged { emojis, decimals } => {
                let emojis = emojis
                    .map(|sas| {
                        sas.emojis
                            .iter()
                            .map(|emoji| SasEmoji {
                                symbol: emoji.symbol.to_owned(),
                                name: emoji.description.to_owned(),
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                stage(VerificationStage::Compare {
                    emojis,
                    decimals: [decimals.0, decimals.1, decimals.2],
                });
            }
            SasState::Confirmed => {
                stage(VerificationStage::Confirmed);
            }
            SasState::Done { .. } => {
                stage(VerificationStage::Done);
                return;
            }
            SasState::Cancelled(info) => {
                stage(VerificationStage::Cancelled(cancel_text(&info, other)));
                return;
            }
            _ => {}
        }
        match changes.next().await {
            Some(next) => state = next,
            None => return,
        }
    }
}

fn cancel_text(info: &CancelInfo, other: &str) -> String {
    match (info.cancelled_by_us(), info.cancel_code()) {
        (_, CancelCode::MismatchedSas) => {
            "The emojis did not match, so nothing was verified.".into()
        }
        (true, CancelCode::User) => "Verification cancelled.".into(),
        (false, CancelCode::User) => format!("{other} cancelled the verification."),
        (_, CancelCode::Timeout) => "The verification timed out.".into(),
        (_, CancelCode::Accepted) => "Another of your devices answered this request.".into(),
        (true, _) => format!("Verification cancelled: {}", info.reason()),
        (false, _) => format!("{other} cancelled: {}", info.reason()),
    }
}
