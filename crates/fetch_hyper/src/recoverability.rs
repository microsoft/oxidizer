// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Recoverability detection for HTTP errors.

use std::error::Error as StdError;

use http_extensions::HttpError;
use seatbelt::{Recovery, RecoveryInfo, RecoveryKind};

/// Determines if an error is recoverable by analyzing the error chain.
pub(crate) fn detect_recoverability(error: &(dyn StdError + 'static)) -> RecoveryInfo {
    let recoverability = for_http_error(error);

    if recoverability.kind() == RecoveryKind::Unknown {
        return for_other_errors(error);
    }

    recoverability
}

fn for_other_errors(error: &(dyn StdError + 'static)) -> RecoveryInfo {
    if let Some(io_error) = error.downcast_ref::<std::io::Error>() {
        return io_error.kind().into();
    }

    if let Some(h2_error) = error.downcast_ref::<h2::Error>() {
        return from_h2_error(h2_error);
    }

    if let Some(hyper_error) = error.downcast_ref::<hyper::Error>() {
        return from_hyper_error(hyper_error);
    }

    error.source().map_or(RecoveryInfo::unknown(), for_other_errors)
}

fn from_hyper_error(error: &hyper::Error) -> RecoveryInfo {
    match error {
        _ if error.is_canceled() => RecoveryInfo::retry(),
        _ if error.is_timeout() => RecoveryInfo::retry(),
        _ if error.is_closed() => RecoveryInfo::retry(),
        _ if error.is_body_write_aborted() => RecoveryInfo::retry(),
        // Hyper preserves transport and HTTP/2 causes as error sources. Inspect
        // those causes before assigning a permanent classification.
        _ if let Some(source) = error.source() => {
            let recoverability = for_other_errors(source);
            if recoverability.kind() == RecoveryKind::Unknown {
                RecoveryInfo::never()
            } else {
                recoverability
            }
        }
        // A Hyper error without a recognized source is permanent for callers.
        // Returning Never also avoids leaking the internal traversal sentinel.
        _ => RecoveryInfo::never(),
    }
}

fn from_h2_error(error: &h2::Error) -> RecoveryInfo {
    // `h2::Error::source()` does not expose I/O errors, but this accessor does.
    if let Some(io_error) = error.get_io() {
        return io_error.kind().into();
    }

    if is_retryable_h2_error(error) {
        RecoveryInfo::retry()
    } else {
        RecoveryInfo::never()
    }
}

fn is_retryable_h2_error(error: &h2::Error) -> bool {
    let Some(reason) = error.reason() else {
        return false;
    };

    if error.is_go_away() {
        error.is_remote()
            && matches!(
                reason,
                h2::Reason::NO_ERROR | h2::Reason::INTERNAL_ERROR | h2::Reason::ENHANCE_YOUR_CALM | h2::Reason::SETTINGS_TIMEOUT
            )
    } else if error.is_reset() {
        error.is_remote()
            && matches!(
                reason,
                h2::Reason::REFUSED_STREAM | h2::Reason::INTERNAL_ERROR | h2::Reason::ENHANCE_YOUR_CALM | h2::Reason::CANCEL
            )
    } else {
        // Hyper can synthesize a bare reason while propagating a remote reset
        // through the request-body path.
        matches!(
            reason,
            h2::Reason::REFUSED_STREAM | h2::Reason::INTERNAL_ERROR | h2::Reason::ENHANCE_YOUR_CALM | h2::Reason::CANCEL
        )
    }
}

fn for_http_error(error: &(dyn StdError + 'static)) -> RecoveryInfo {
    if let Some(http_error) = error.downcast_ref::<HttpError>() {
        let recoverability = http_error.recovery();

        if recoverability.kind() != RecoveryKind::Unknown {
            return recoverability;
        }
    }

    error.source().map_or(RecoveryInfo::unknown(), for_http_error)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::future::poll_fn;
    use std::io::ErrorKind;
    use std::pin::Pin;
    use std::task::{Context, Poll};

    use hyper_util::rt::TokioIo;
    use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, DuplexStream, ReadBuf};

    use super::*;
    use crate::testing::{TestError, create_hyper_error};

    const TEST_URI: &str = "http://in-memory.invalid/";
    const H2_PREFACE: [u8; 24] = *b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";

    #[test]
    fn unknown_wrapper_respects_nested_explicit_recovery() {
        let nested = HttpError::other(
            std::io::Error::new(ErrorKind::TimedOut, "inner-timeout"),
            RecoveryInfo::never(),
            crate::error_labels::LABEL_CONNECT,
        );
        let outer = HttpError::other(nested, RecoveryInfo::unknown(), crate::error_labels::LABEL_CONNECT);
        assert_eq!(detect_recoverability(&outer), RecoveryInfo::never());
    }

    #[test]
    fn dropped_connection_reports_retryable_cancellation() {
        tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
            let (io, _peer) = tokio::io::duplex(128);
            let (mut sender, connection) =
                hyper::client::conn::http1::handshake::<_, http_body_util::Empty<bytes::Bytes>>(hyper_util::rt::TokioIo::new(io))
                    .await
                    .unwrap();
            drop(connection);
            let error = sender
                .send_request(http::Request::new(http_body_util::Empty::new()))
                .await
                .unwrap_err();
            assert!(error.is_canceled(), "{error:?}");
            assert_eq!(from_hyper_error(&error), RecoveryInfo::retry());
            let error = sender.ready().await.unwrap_err();
            assert!(error.is_closed(), "{error:?}");
            assert_eq!(from_hyper_error(&error), RecoveryInfo::retry());
        });
    }

    #[test]
    fn short_outgoing_body_is_a_retryable_write_abort() {
        tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
            let body = http_body_util::StreamBody::new(futures::stream::empty::<
                std::result::Result<hyper::body::Frame<bytes::Bytes>, std::convert::Infallible>,
            >());
            let (io, _peer) = tokio::io::duplex(4096);
            let (mut sender, connection) = hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(io))
                .await
                .unwrap();
            let driver = tokio::spawn(connection);
            let request = http::Request::builder()
                .header(http::header::CONTENT_LENGTH, "4")
                .body(body)
                .unwrap();
            let error = sender.send_request(request).await.unwrap_err();
            assert!(error.is_body_write_aborted(), "{error:?}");
            assert_eq!(from_hyper_error(&error), RecoveryInfo::retry());
            driver.await.unwrap().unwrap();
        });
    }

    #[test]
    fn unknown_http_wrapper_defers_to_inner_recovery() {
        let error = HttpError::other(
            std::io::Error::new(ErrorKind::TimedOut, "timeout-marker"),
            RecoveryInfo::unknown(),
            crate::error_labels::LABEL_CONNECT,
        );
        assert_eq!(detect_recoverability(&error), RecoveryInfo::retry());
    }

    #[test]
    fn unknown_error_returns_unknown() {
        let err = TestError::new("dummy");
        assert_eq!(detect_recoverability(&err), RecoveryInfo::unknown());
    }

    #[test]
    fn http_error_recoverability_takes_priority() {
        let validation = HttpError::validation("test validation error");
        assert_eq!(detect_recoverability(&validation), RecoveryInfo::never());

        let io = HttpError::from(std::io::Error::new(ErrorKind::TimedOut, "timeout"));
        assert_eq!(detect_recoverability(&io), RecoveryInfo::retry());
    }

    #[test]
    fn error_chain_traversal_finds_recoverable_io_error() {
        let io = std::io::Error::new(ErrorKind::TimedOut, "timeout");
        let inner = TestError::new("inner").with_inner(io);
        let outer = TestError::new("outer").with_inner(inner);
        assert_eq!(detect_recoverability(&outer), RecoveryInfo::retry());
    }

    #[test]
    fn http_error_priority_over_io_error_in_chain() {
        let http_err = HttpError::validation("validation error");
        let wrapped_http = TestError::new("wrapped").with_inner(http_err);
        let wrapped_io = std::io::Error::other(wrapped_http);
        let top = TestError::new("top").with_inner(wrapped_io);
        assert_eq!(detect_recoverability(&top), RecoveryInfo::never());
    }

    #[test]
    fn hyper_error_path_returns_never_for_unrelated_failure() {
        let hyper_err = create_hyper_error();
        assert_eq!(from_hyper_error(&hyper_err), RecoveryInfo::never());
    }

    #[test]
    fn detect_recoverability_unwraps_hyper_error_via_chain() {
        // Drives the `for_other_errors` branch that downcasts to hyper::Error.
        let hyper_err = create_hyper_error();
        // Wrap in a TestError so the top-level downcast to HttpError / io::Error
        // both fail and the chain traversal must reach the hyper::Error.
        let wrapped = TestError::new("wrapped").with_inner(hyper_err);
        // Unrelated failure resolves to Never via from_hyper_error.
        assert_eq!(detect_recoverability(&wrapped), RecoveryInfo::never());
    }

    #[test]
    fn io_error_kind_drives_recoverability() {
        let timed_out = std::io::Error::new(ErrorKind::TimedOut, "timeout");
        assert_eq!(detect_recoverability(&timed_out), RecoveryInfo::retry());
    }

    #[test]
    fn retryable_bare_reasons_are_retryable() {
        for reason in [
            h2::Reason::REFUSED_STREAM,
            h2::Reason::INTERNAL_ERROR,
            h2::Reason::ENHANCE_YOUR_CALM,
            h2::Reason::CANCEL,
        ] {
            let error = h2::Error::from(reason);

            assert!(!error.is_reset());
            assert!(!error.is_go_away());
            assert!(!error.is_remote());
            assert_eq!(error.reason(), Some(reason));
            assert_eq!(from_h2_error(&error), RecoveryInfo::retry());
        }
    }

    #[test]
    fn non_retryable_bare_reasons_are_not_retryable() {
        for reason in [
            h2::Reason::NO_ERROR,
            h2::Reason::PROTOCOL_ERROR,
            h2::Reason::INADEQUATE_SECURITY,
            h2::Reason::HTTP_1_1_REQUIRED,
            h2::Reason::SETTINGS_TIMEOUT,
            h2::Reason::from(0xff),
        ] {
            let error = h2::Error::from(reason);

            assert!(!error.is_reset());
            assert!(!error.is_go_away());
            assert!(!error.is_remote());
            assert_eq!(error.reason(), Some(reason));
            assert_eq!(from_h2_error(&error), RecoveryInfo::never());
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn retryable_remote_resets_are_retryable() {
        for reason in [
            h2::Reason::REFUSED_STREAM,
            h2::Reason::INTERNAL_ERROR,
            h2::Reason::ENHANCE_YOUR_CALM,
            h2::Reason::CANCEL,
        ] {
            let error = hyper_error_from_remote_reset(reason).await;
            let h2_error = h2_source(&error);

            assert!(h2_error.is_reset());
            assert!(!h2_error.is_go_away());
            assert!(h2_error.is_remote());
            assert_eq!(h2_error.reason(), Some(reason));
            assert_eq!(from_hyper_error(&error), RecoveryInfo::retry());
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn non_retryable_remote_resets_are_not_retryable() {
        for reason in [
            h2::Reason::NO_ERROR,
            h2::Reason::PROTOCOL_ERROR,
            h2::Reason::FLOW_CONTROL_ERROR,
            h2::Reason::FRAME_SIZE_ERROR,
            h2::Reason::COMPRESSION_ERROR,
            h2::Reason::INADEQUATE_SECURITY,
            h2::Reason::HTTP_1_1_REQUIRED,
            h2::Reason::SETTINGS_TIMEOUT,
            h2::Reason::from(0xff),
        ] {
            let error = hyper_error_from_remote_reset(reason).await;
            let h2_error = h2_source(&error);

            assert!(h2_error.is_reset());
            assert!(!h2_error.is_go_away());
            assert!(h2_error.is_remote());
            assert_eq!(h2_error.reason(), Some(reason));
            assert_eq!(from_hyper_error(&error), RecoveryInfo::never());
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn retryable_remote_goaways_from_scripted_peer_are_retryable() {
        for reason in [
            h2::Reason::NO_ERROR,
            h2::Reason::INTERNAL_ERROR,
            h2::Reason::ENHANCE_YOUR_CALM,
            h2::Reason::SETTINGS_TIMEOUT,
        ] {
            let error = h2_error_from_scripted_goaway(reason).await;

            assert!(!error.is_reset());
            assert!(error.is_go_away());
            assert!(error.is_remote());
            assert_eq!(error.reason(), Some(reason));
            assert_eq!(from_h2_error(&error), RecoveryInfo::retry());
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn non_retryable_remote_goaways_from_scripted_peer_are_not_retryable() {
        for reason in [
            h2::Reason::PROTOCOL_ERROR,
            h2::Reason::REFUSED_STREAM,
            h2::Reason::INADEQUATE_SECURITY,
            h2::Reason::HTTP_1_1_REQUIRED,
            h2::Reason::CANCEL,
            h2::Reason::from(0xff),
        ] {
            let error = h2_error_from_scripted_goaway(reason).await;

            assert!(!error.is_reset());
            assert!(error.is_go_away());
            assert!(error.is_remote());
            assert_eq!(error.reason(), Some(reason));
            assert_eq!(from_h2_error(&error), RecoveryInfo::never());
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn h2_user_error_without_reason_is_not_retryable() {
        let (client_io, _peer) = tokio::io::duplex(4096);
        let (mut sender, _connection) = h2::client::handshake(client_io).await.unwrap();
        let request = http::Request::builder()
            .uri(TEST_URI)
            .header(http::header::CONNECTION, "close")
            .body(())
            .unwrap();

        let error = sender.send_request(request, true).unwrap_err();

        assert!(error.get_io().is_none());
        assert_eq!(error.reason(), None);
        assert!(!error.is_reset());
        assert!(!error.is_go_away());
        assert!(!error.is_remote());
        assert_eq!(from_h2_error(&error), RecoveryInfo::never());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn retryable_local_resets_are_not_retryable() {
        for reason in [
            h2::Reason::REFUSED_STREAM,
            h2::Reason::INTERNAL_ERROR,
            h2::Reason::ENHANCE_YOUR_CALM,
            h2::Reason::CANCEL,
        ] {
            let error = h2_error_from_local_reset(reason).await;

            assert!(error.get_io().is_none());
            assert_eq!(error.reason(), Some(reason));
            assert!(error.is_reset());
            assert!(!error.is_go_away());
            assert!(!error.is_remote());
            assert_eq!(from_h2_error(&error), RecoveryInfo::never());
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn retryable_local_goaways_are_not_retryable() {
        for reason in [
            h2::Reason::NO_ERROR,
            h2::Reason::INTERNAL_ERROR,
            h2::Reason::ENHANCE_YOUR_CALM,
            h2::Reason::SETTINGS_TIMEOUT,
        ] {
            let error = h2_error_from_local_goaway(reason).await;

            assert!(error.get_io().is_none());
            assert_eq!(error.reason(), Some(reason));
            assert!(!error.is_reset());
            assert!(error.is_go_away());
            assert!(!error.is_remote());
            assert_eq!(from_h2_error(&error), RecoveryInfo::never());
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn local_http2_protocol_error_is_not_retryable() {
        let (client_io, mut peer) = tokio::io::duplex(4096);
        let (sender, connection) = h2::client::handshake(client_io).await.unwrap();
        let peer = tokio::spawn(async move {
            let mut preface = [0; 24];
            peer.read_exact(&mut preface).await.unwrap();
            assert_eq!(preface, H2_PREFACE);
            assert_eq!(read_h2_frame(&mut peer).await.0, 4);

            // A SETTINGS frame must have a payload length divisible by six.
            // The one-byte payload makes h2 detect and own the protocol error.
            peer.write_all(&[0, 0, 1, 4, 0, 0, 0, 0, 0, 0]).await.unwrap();
            assert_eq!(read_h2_frame(&mut peer).await.0, 7);
        });

        let error = connection.await.unwrap_err();
        drop(sender);
        peer.await.unwrap();

        assert!(!error.is_reset());
        assert!(error.is_go_away());
        assert!(error.is_library(), "{error:?}");
        assert!(!error.is_remote());
        assert_eq!(error.reason(), Some(h2::Reason::PROTOCOL_ERROR));
        assert_eq!(from_h2_error(&error), RecoveryInfo::never());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn h2_io_error_kinds_drive_recoverability() {
        for (kind, expected) in [
            (ErrorKind::ConnectionReset, RecoveryInfo::retry()),
            (ErrorKind::Other, RecoveryInfo::never()),
        ] {
            let error = h2_error_from_io(kind).await;
            let io_error = error.get_io().unwrap();

            assert_eq!(io_error.kind(), kind);
            assert!(!error.is_reset());
            assert!(!error.is_go_away());
            assert!(!error.is_remote());
            assert_eq!(error.reason(), None);
            assert_eq!(from_h2_error(&error), expected);
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn hyper_io_error_kinds_drive_recoverability() {
        for (kind, expected) in [
            (ErrorKind::ConnectionReset, RecoveryInfo::retry()),
            (ErrorKind::TimedOut, RecoveryInfo::retry()),
            (ErrorKind::HostUnreachable, RecoveryInfo::unavailable()),
            (ErrorKind::Other, RecoveryInfo::never()),
        ] {
            let error = hyper_error_from_io(kind).await;
            let io_error = error.source().unwrap().downcast_ref::<std::io::Error>().unwrap();

            assert_eq!(io_error.kind(), kind);
            assert_eq!(from_hyper_error(&error), expected);
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn hyper_parse_error_without_source_is_not_retryable() {
        let error = hyper_parse_error().await;

        assert!(error.source().is_none());
        assert_eq!(from_hyper_error(&error), RecoveryInfo::never());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn hyper_error_with_unrecognized_source_is_not_retryable() {
        let error = hyper_error_from_body(TestError::new("body-marker")).await;

        assert!(error.source().unwrap().is::<TestError>());
        assert_eq!(from_hyper_error(&error), RecoveryInfo::never());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn explicit_http_recovery_overrides_refused_stream() {
        let hyper_error = hyper_error_from_remote_reset(h2::Reason::REFUSED_STREAM).await;
        assert_eq!(from_hyper_error(&hyper_error), RecoveryInfo::retry());

        let error = HttpError::other(hyper_error, RecoveryInfo::never(), crate::error_labels::LABEL_CONNECT);
        assert_eq!(detect_recoverability(&error), RecoveryInfo::never());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn legacy_client_refused_stream_is_retryable() {
        let (client_io, server_io) = tokio::io::duplex(4096);
        let connector = ScriptedH2Connector::new(client_io);
        let client = legacy_client(connector);
        let server = tokio::spawn(reset_h2_request(server_io, h2::Reason::REFUSED_STREAM));

        let error = client.get(TEST_URI.parse().unwrap()).await.unwrap_err();
        let h2_error = h2_source(hyper_source(&error));

        assert!(h2_error.is_reset());
        assert!(!h2_error.is_go_away());
        assert!(h2_error.is_remote());
        assert_eq!(h2_error.reason(), Some(h2::Reason::REFUSED_STREAM));
        assert_eq!(detect_recoverability(&error), RecoveryInfo::retry());
        server.await.unwrap();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn legacy_client_graceful_goaway_is_retryable() {
        let (client_io, peer) = tokio::io::duplex(4096);
        let connector = ScriptedH2Connector::new(client_io);
        let client = legacy_client(connector);
        let peer = tokio::spawn(script_goaway(peer, h2::Reason::NO_ERROR));

        let error = client.get(TEST_URI.parse().unwrap()).await.unwrap_err();
        let h2_error = h2_source(hyper_source(&error));

        assert!(!h2_error.is_reset());
        assert!(h2_error.is_go_away());
        assert!(h2_error.is_remote());
        assert_eq!(h2_error.reason(), Some(h2::Reason::NO_ERROR));
        assert_eq!(detect_recoverability(&error), RecoveryInfo::retry());
        peer.await.unwrap();
    }

    async fn hyper_error_from_remote_reset(reason: h2::Reason) -> hyper::Error {
        let (client_io, server_io) = tokio::io::duplex(4096);
        let (mut sender, connection) = hyper::client::conn::http2::handshake(hyper_util::rt::TokioExecutor::new(), TokioIo::new(client_io))
            .await
            .unwrap();
        let server = tokio::spawn(reset_h2_request(server_io, reason));
        let driver = tokio::spawn(connection);

        let error = sender
            .send_request(http::Request::new(http_body_util::Empty::<bytes::Bytes>::new()))
            .await
            .unwrap_err();
        // The reset has already crossed the connection boundary. The driver is
        // no longer needed to assert the request error's provenance.
        server.await.unwrap();
        driver.abort();
        error
    }

    async fn reset_h2_request(io: DuplexStream, reason: h2::Reason) {
        let mut connection = h2::server::handshake(io).await.unwrap();
        let (_request, mut respond) = connection.accept().await.unwrap().unwrap();
        respond.send_reset(reason);

        // Poll the server connection once more so h2 serializes the queued
        // RST_STREAM frame before this helper returns.
        poll_fn(|cx| {
            let _ = connection.poll_accept(cx);
            Poll::Ready(())
        })
        .await;
    }

    async fn h2_error_from_scripted_goaway(reason: h2::Reason) -> h2::Error {
        let (client_io, peer) = tokio::io::duplex(4096);
        let (mut sender, connection) = h2::client::handshake(client_io).await.unwrap();
        let peer = tokio::spawn(script_goaway(peer, reason));
        let driver = tokio::spawn(connection);
        let (response, _send) = sender.send_request(http::Request::new(()), true).unwrap();

        let error = response.await.unwrap_err();
        peer.await.unwrap();
        driver.abort();
        error
    }

    async fn h2_error_from_local_reset(reason: h2::Reason) -> h2::Error {
        let (client_io, _peer) = tokio::io::duplex(4096);
        let (mut sender, _connection) = h2::client::handshake(client_io).await.unwrap();
        let (response, mut send_stream) = sender
            .send_request(http::Request::builder().uri(TEST_URI).body(()).unwrap(), false)
            .unwrap();

        send_stream.send_reset(reason);
        response.await.unwrap_err()
    }

    async fn h2_error_from_local_goaway(reason: h2::Reason) -> h2::Error {
        let (client_io, server_io) = tokio::io::duplex(4096);
        let (client, server) = tokio::join!(h2::client::handshake(client_io), h2::server::handshake(server_io));
        let (mut sender, client_connection) = client.unwrap();
        let mut server_connection = server.unwrap();
        let client_driver = tokio::spawn(client_connection);
        let (_response, _send_stream) = sender
            .send_request(http::Request::builder().uri(TEST_URI).body(()).unwrap(), false)
            .unwrap();
        let (request, _respond) = server_connection.accept().await.unwrap().unwrap();
        let mut receive_stream = request.into_body();

        server_connection.abrupt_shutdown(reason);
        let error = receive_stream.data().await.unwrap().unwrap_err();

        client_driver.abort();
        error
    }

    async fn script_goaway(mut peer: DuplexStream, reason: h2::Reason) {
        let mut preface = [0; 24];
        peer.read_exact(&mut preface).await.unwrap();
        assert_eq!(preface, H2_PREFACE);
        assert_eq!(read_h2_frame(&mut peer).await.0, 4);

        // The empty server SETTINGS frame permits the client to open stream 1.
        peer.write_all(&[0, 0, 0, 4, 0, 0, 0, 0, 0]).await.unwrap();
        loop {
            let (kind, payload) = read_h2_frame(&mut peer).await;
            if kind == 1 {
                assert!(!payload.is_empty());
                break;
            }
        }

        // GOAWAY frame: length 8, type 7, stream 0, last-stream-id 0, reason.
        let reason_bytes = u32::from(reason).to_be_bytes();
        peer.write_all(&[
            0,
            0,
            8,
            7,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            reason_bytes[0],
            reason_bytes[1],
            reason_bytes[2],
            reason_bytes[3],
        ])
        .await
        .unwrap();
    }

    async fn read_h2_frame(peer: &mut DuplexStream) -> (u8, Vec<u8>) {
        let mut header = [0; 9];
        peer.read_exact(&mut header).await.unwrap();
        let length = usize::from(header[0]) * 65_536 + usize::from(header[1]) * 256 + usize::from(header[2]);
        let mut payload = vec![0; length];
        peer.read_exact(&mut payload).await.unwrap();
        (header[3], payload)
    }

    async fn h2_error_from_io(kind: ErrorKind) -> h2::Error {
        let (_sender, connection) = h2::client::handshake(FailingTokioIo(kind)).await.unwrap();
        connection.await.unwrap_err()
    }

    async fn hyper_error_from_io(kind: ErrorKind) -> hyper::Error {
        let (_, connection) =
            hyper::client::conn::http1::handshake::<_, http_body_util::Empty<bytes::Bytes>>(TokioIo::new(FailingTokioIo(kind)))
                .await
                .unwrap();
        connection.await.unwrap_err()
    }

    async fn hyper_parse_error() -> hyper::Error {
        let (client_io, mut peer) = tokio::io::duplex(4096);
        let (mut sender, connection) =
            hyper::client::conn::http1::handshake::<_, http_body_util::Empty<bytes::Bytes>>(TokioIo::new(client_io))
                .await
                .unwrap();
        let peer = tokio::spawn(async move {
            read_http1_headers(&mut peer).await;
            peer.write_all(b"NOT-HTTP\r\n").await.unwrap();
        });
        let driver = tokio::spawn(connection);
        let error = sender
            .send_request(http::Request::new(http_body_util::Empty::new()))
            .await
            .unwrap_err();

        peer.await.unwrap();
        driver.abort();
        error
    }

    async fn hyper_error_from_body(error: TestError) -> hyper::Error {
        let (server_io, mut peer) = tokio::io::duplex(4096);
        let service = hyper::service::service_fn(move |_request| {
            let error = TestError::new(error.to_string());
            async move { Err::<http::Response<http_body_util::Empty<bytes::Bytes>>, _>(error) }
        });
        let connection = hyper::server::conn::http1::Builder::new().serve_connection(TokioIo::new(server_io), service);
        let peer = tokio::spawn(async move {
            peer.write_all(b"GET / HTTP/1.1\r\nHost: in-memory.invalid\r\nConnection: close\r\n\r\n")
                .await
                .unwrap();
            std::future::pending::<()>().await;
        });
        let error = connection.await.unwrap_err();
        peer.abort();
        error
    }

    async fn read_http1_headers(peer: &mut DuplexStream) {
        let mut request = Vec::new();
        let mut buffer = [0; 64];
        loop {
            let count = peer.read(&mut buffer).await.unwrap();
            assert_ne!(count, 0);
            request.extend_from_slice(&buffer[..count]);
            if request.windows(4).any(|window| window == b"\r\n\r\n") {
                break;
            }
        }
    }

    fn h2_source(error: &hyper::Error) -> &h2::Error {
        error.source().unwrap().downcast_ref::<h2::Error>().unwrap()
    }

    fn hyper_source(error: &hyper_util::client::legacy::Error) -> &hyper::Error {
        error.source().unwrap().downcast_ref::<hyper::Error>().unwrap()
    }

    fn legacy_client(
        connector: ScriptedH2Connector,
    ) -> hyper_util::client::legacy::Client<ScriptedH2Connector, http_body_util::Empty<bytes::Bytes>> {
        hyper_util::client::legacy::Client::builder(hyper_util::rt::TokioExecutor::new())
            .http2_only(true)
            .build(connector)
    }

    #[derive(Clone)]
    struct ScriptedH2Connector(std::sync::Arc<std::sync::Mutex<Option<DuplexStream>>>);

    impl ScriptedH2Connector {
        fn new(io: DuplexStream) -> Self {
            Self(std::sync::Arc::new(std::sync::Mutex::new(Some(io))))
        }
    }

    impl tower::Service<http::Uri> for ScriptedH2Connector {
        type Response = ScriptedH2Io;
        type Error = std::io::Error;
        type Future = std::future::Ready<std::result::Result<Self::Response, Self::Error>>;

        fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<std::result::Result<(), Self::Error>> {
            Poll::Ready(Ok(()))
        }

        fn call(&mut self, _request: http::Uri) -> Self::Future {
            let io = self.0.lock().unwrap().take().unwrap();
            std::future::ready(Ok(ScriptedH2Io(TokioIo::new(io))))
        }
    }

    struct ScriptedH2Io(TokioIo<DuplexStream>);

    impl hyper::rt::Read for ScriptedH2Io {
        fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: hyper::rt::ReadBufCursor<'_>) -> Poll<std::io::Result<()>> {
            Pin::new(&mut self.get_mut().0).poll_read(cx, buf)
        }
    }

    impl hyper::rt::Write for ScriptedH2Io {
        fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<std::io::Result<usize>> {
            Pin::new(&mut self.get_mut().0).poll_write(cx, buf)
        }

        fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Pin::new(&mut self.get_mut().0).poll_flush(cx)
        }

        fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Pin::new(&mut self.get_mut().0).poll_shutdown(cx)
        }
    }

    impl hyper_util::client::legacy::connect::Connection for ScriptedH2Io {
        fn connected(&self) -> hyper_util::client::legacy::connect::Connected {
            hyper_util::client::legacy::connect::Connected::new()
        }
    }

    struct FailingTokioIo(ErrorKind);

    impl AsyncRead for FailingTokioIo {
        fn poll_read(self: Pin<&mut Self>, _cx: &mut Context<'_>, _buf: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
            Poll::Ready(Err(std::io::Error::new(self.0, "scripted read failure")))
        }
    }

    impl AsyncWrite for FailingTokioIo {
        fn poll_write(self: Pin<&mut Self>, _cx: &mut Context<'_>, buf: &[u8]) -> Poll<std::io::Result<usize>> {
            Poll::Ready(Ok(buf.len()))
        }

        fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }
}
