use std::time::Duration;

use axum::{
    extract::{
        State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::StatusCode,
    response::{IntoResponse, Response},
};
use blackbox_store::Store;

pub(super) async fn upgrade(State(store): State<Store>, ws: WebSocketUpgrade) -> Response {
    // Establish the cursor before returning the handshake, including commits
    // made before Axum starts polling the upgraded socket.
    match store.live_cursor().await {
        Ok(cursor) => ws.on_upgrade(move |socket| serve(socket, store, cursor)),
        Err(error) => {
            tracing::error!(%error, "could not start live feed");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

async fn serve(mut socket: WebSocket, store: Store, mut cursor: i64) {
    let mut notifications = store.subscribe();
    loop {
        match store.next_live_change(cursor).await {
            Ok(Some((sequence, message))) => {
                let json =
                    tokio::task::spawn_blocking(move || serde_json::to_string(&message)).await;
                let Ok(Ok(text)) = json else { break };
                if socket.send(Message::Text(text.into())).await.is_err() {
                    break;
                }
                cursor = sequence;
            }
            Ok(None) => {
                tokio::select! {
                    incoming = socket.recv() => if matches!(incoming, None | Some(Err(_) | Ok(Message::Close(_)))) { break },
                    _ = notifications.recv() => (),
                    // Independent MCP processes commit to the same WAL but do not share a sender.
                    _ = tokio::time::sleep(Duration::from_millis(200)) => (),
                }
            }
            Err(error) => {
                tracing::error!(%error, "could not read live changes");
                break;
            }
        }
    }
}
