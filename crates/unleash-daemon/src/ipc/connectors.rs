// SPDX-License-Identifier: Apache-2.0
//! Handlers IPC pour les connecteurs, comptes OAuth et la synchronisation.

use std::sync::Arc;

use unleash_protocol::IpcError;

use crate::auth::AuthenticatedSession;

use super::{DaemonRuntimeState, DispatchRequest, DispatchResponse};

#[expect(
    clippy::unused_async,
    reason = "Squelette asynchrone prêt pour le câblage Wave 3B des connecteurs"
)]
pub(super) async fn try_dispatch(
    _state: &Arc<DaemonRuntimeState>,
    _session: &AuthenticatedSession,
    _req: DispatchRequest<'_>,
) -> Option<Result<DispatchResponse, IpcError>> {
    None
}
