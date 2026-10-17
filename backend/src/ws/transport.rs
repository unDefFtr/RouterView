//! Shared WebSocket transport policy for both protocol versions: shutdown
//! notification, bounded sends, close frames, and client data-message policy.

use axum::extract::ws::{CloseFrame, Message};
use futures_util::SinkExt;
use std::{future::Future, time::Duration};
use tokio::sync::watch;
use tracing::{debug, warn};

pub(crate) const SESSION_SEND_TIMEOUT: Duration = Duration::from_secs(5);
pub(crate) const SESSION_CLOSE_TIMEOUT: Duration = Duration::from_secs(1);

pub(crate) enum SendAttempt<E> {
    Sent,
    Failed(E),
    Shutdown,
    TimedOut,
}

pub(crate) fn shutdown_close_frame() -> CloseFrame {
    CloseFrame {
        code: 1001,
        reason: "server shutting down".into(),
    }
}

pub(crate) async fn send_while_running<S>(
    sender: &mut S,
    message: Message,
    shutdown_rx: &mut watch::Receiver<bool>,
) -> bool
where
    S: futures_util::Sink<Message> + Unpin,
    S::Error: std::fmt::Display,
{
    match await_send_or_shutdown(sender.send(message), shutdown_rx, SESSION_SEND_TIMEOUT).await {
        SendAttempt::Sent => true,
        SendAttempt::Failed(error) => {
            debug!("Failed to send WS message: {error}");
            false
        }
        SendAttempt::Shutdown => {
            send_close(sender, shutdown_close_frame()).await;
            false
        }
        SendAttempt::TimedOut => {
            warn!("Timed out sending WebSocket message");
            false
        }
    }
}

pub(crate) async fn send_close<S>(sender: &mut S, frame: CloseFrame)
where
    S: futures_util::Sink<Message> + Unpin,
    S::Error: std::fmt::Display,
{
    match tokio::time::timeout(
        SESSION_CLOSE_TIMEOUT,
        sender.send(Message::Close(Some(frame))),
    )
    .await
    {
        Ok(Ok(())) => {}
        Ok(Err(error)) => debug!("Failed to send WebSocket close frame: {error}"),
        Err(_) => warn!("Timed out sending WebSocket close frame"),
    }
}

pub(crate) async fn await_send_or_shutdown<F, E>(
    send: F,
    shutdown_rx: &mut watch::Receiver<bool>,
    timeout: Duration,
) -> SendAttempt<E>
where
    F: Future<Output = Result<(), E>>,
{
    if *shutdown_rx.borrow() {
        return SendAttempt::Shutdown;
    }

    tokio::select! {
        biased;
        _ = wait_for_session_shutdown(shutdown_rx) => SendAttempt::Shutdown,
        result = tokio::time::timeout(timeout, send) => match result {
            Ok(Ok(())) => SendAttempt::Sent,
            Ok(Err(error)) => SendAttempt::Failed(error),
            Err(_) => SendAttempt::TimedOut,
        },
    }
}

pub(crate) async fn wait_for_session_shutdown(shutdown_rx: &mut watch::Receiver<bool>) {
    if *shutdown_rx.borrow() {
        return;
    }
    while shutdown_rx.changed().await.is_ok() {
        if *shutdown_rx.borrow() {
            return;
        }
    }
}

pub(crate) fn is_client_data_message(message: &Message) -> bool {
    matches!(message, Message::Text(_) | Message::Binary(_))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn text_and_binary_client_messages_are_policy_violations() {
        assert!(is_client_data_message(&Message::Text("unexpected".into())));
        assert!(is_client_data_message(&Message::Binary(
            vec![1, 2, 3].into()
        )));
        assert!(!is_client_data_message(&Message::Ping(vec![].into())));
        assert!(!is_client_data_message(&Message::Pong(vec![].into())));
    }

    #[test]
    fn process_shutdown_uses_going_away_close_frame() {
        let frame = shutdown_close_frame();
        assert_eq!(frame.code, 1001);
        assert_eq!(frame.reason, "server shutting down");
    }

    #[tokio::test]
    async fn initial_send_observes_shutdown_that_was_already_requested() {
        let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
        shutdown_tx.send_replace(true);
        let mut shutdown_rx = shutdown_rx;

        let result = await_send_or_shutdown(
            std::future::ready(Ok::<(), ()>(())),
            &mut shutdown_rx,
            Duration::from_secs(1),
        )
        .await;
        assert!(matches!(result, SendAttempt::Shutdown));
    }

    #[tokio::test]
    async fn slow_initial_send_is_cancelled_by_shutdown() {
        let (shutdown_tx, mut shutdown_rx) = tokio::sync::watch::channel(false);
        let send = async { std::future::pending::<Result<(), ()>>().await };
        let waiter = tokio::spawn(async move {
            await_send_or_shutdown(send, &mut shutdown_rx, Duration::from_secs(60)).await
        });
        tokio::task::yield_now().await;

        shutdown_tx.send_replace(true);
        let result = tokio::time::timeout(Duration::from_secs(1), waiter)
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(result, SendAttempt::Shutdown));
    }
}
