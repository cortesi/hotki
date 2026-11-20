use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use hotki_protocol::MsgToUI;
use tracing::{error, warn};

use super::registry::ClientRegistry;
use crate::loop_wake::{self, WakeEvent};

/// Fan out one queued UI event to all currently connected clients.
pub(super) async fn broadcast_event(
    registry: &ClientRegistry,
    shutdown: &Arc<AtomicBool>,
    event: MsgToUI,
) {
    if shutdown.load(Ordering::SeqCst) {
        return;
    }

    let clients_snapshot = registry.snapshot().await;
    if clients_snapshot.is_empty() {
        return;
    }
    let params = match mrpc::serialize_params(&event) {
        Ok(params) => params,
        Err(err) => {
            error!("Failed to encode event for broadcast: {}", err);
            return;
        }
    };

    for client in clients_snapshot {
        let result = client.sender.send_notification("notify", &params).await;
        if let Err(err) = result {
            warn!("Dropping disconnected client (send failed): {:?}", err);
            if registry.remove(client.id).await {
                let _ = loop_wake::post_user_event(WakeEvent::ClientDisconnected);
            }
        }
    }
}
