#![deny(warnings)]

use futures::{future::poll_fn, StreamExt};
use h2_support::prelude::*;
use http::{Response, StatusCode};

#[tokio::test]
async fn informational_after_final_headers_is_rejected() {
    h2_support::trace_init!();
    for end_stream in [false, true] {
        let (io, mut client) = mock::new();
        let client = async move {
            client.assert_server_handshake().await;
            client
                .send_frame(
                    frames::headers(1)
                        .request("GET", "https://example.com/")
                        .eos(),
                )
                .await;
            let headers = frames::headers(1).response(StatusCode::OK);
            client
                .recv_frame(if end_stream { headers.eos() } else { headers })
                .await;
            if !end_stream {
                client.recv_frame(frames::data(1, &b"done"[..]).eos()).await;
            }
        };
        let srv = async move {
            let mut srv = server::handshake(io).await.unwrap();
            let (_req, mut stream) = srv.next().await.unwrap().unwrap();
            let mut body = stream.send_response(Response::new(()), end_stream).unwrap();
            let interim = Response::builder().status(103).body(()).unwrap();
            assert!(stream.send_informational(interim).is_err());
            if !end_stream {
                body.send_data(Bytes::from_static(b"done"), true).unwrap();
            }
            assert!(srv.next().await.is_none());
        };
        tokio::time::timeout(Duration::from_secs(3), join(client, srv))
            .await
            .expect("final response exchange must complete");
    }
}

#[tokio::test]
async fn informational_after_local_reset_is_rejected() {
    h2_support::trace_init!();
    let (io, mut client) = mock::new();
    let client = async move {
        client.assert_server_handshake().await;
        client
            .send_frame(
                frames::headers(1)
                    .request("GET", "https://example.com/")
                    .eos(),
            )
            .await;
        client.recv_frame(frames::reset(1).cancel()).await;
    };
    let srv = async move {
        let mut srv = server::handshake(io).await.unwrap();
        let (_req, mut stream) = srv.next().await.unwrap().unwrap();
        stream.send_reset(Reason::CANCEL);
        let interim = Response::builder().status(103).body(()).unwrap();
        assert!(stream.send_informational(interim).is_err());
        assert!(srv.next().await.is_none());
    };
    tokio::time::timeout(Duration::from_secs(3), join(client, srv))
        .await
        .expect("local reset exchange must complete");
}

#[tokio::test]
async fn informational_after_peer_reset_is_rejected() {
    h2_support::trace_init!();
    let (io, mut client) = mock::new();
    let (accepted, request_accepted) = tokio::sync::oneshot::channel();
    let client = async move {
        client.assert_server_handshake().await;
        client
            .send_frame(
                frames::headers(1)
                    .request("GET", "https://example.com/")
                    .eos(),
            )
            .await;
        request_accepted.await.unwrap();
        client.send_frame(frames::reset(1).cancel()).await;
    };
    let srv = async move {
        let mut srv = server::handshake(io).await.unwrap();
        let (_req, mut stream) = srv.next().await.unwrap().unwrap();
        accepted.send(()).unwrap();
        let connection = async move { assert!(srv.next().await.is_none()) };
        let rejected = async move {
            // Observe processing of the reset, rather than racing its delivery.
            let reason = poll_fn(|cx| stream.poll_reset(cx)).await.unwrap();
            assert_eq!(reason, Reason::CANCEL);
            let interim = Response::builder().status(103).body(()).unwrap();
            assert!(stream.send_informational(interim).is_err());
        };
        join(connection, rejected).await;
    };
    tokio::time::timeout(Duration::from_secs(3), join(client, srv))
        .await
        .expect("peer reset exchange must complete");
}

#[tokio::test]
async fn send_100_continue() {
    h2_support::trace_init!();
    let (io, mut client) = mock::new();

    let client = async move {
        let settings = client.assert_server_handshake().await;
        assert_default_settings!(settings);

        // Send a POST request
        client
            .send_frame(frames::headers(1).request("POST", "https://example.com/"))
            .await;

        // Expect 100 Continue response first
        client
            .recv_frame(frames::headers(1).response(StatusCode::CONTINUE))
            .await;

        // Send request body after receiving 100 Continue
        client
            .send_frame(frames::data(1, &b"request body"[..]).eos())
            .await;

        // Expect final response
        client
            .recv_frame(frames::headers(1).response(StatusCode::OK).eos())
            .await;
    };

    let srv = async move {
        let mut srv = server::handshake(io).await.expect("handshake");
        let (req, mut stream) = srv.next().await.unwrap().unwrap();

        assert_eq!(req.method(), &http::Method::POST);

        // Send 100 Continue informational response
        let continue_response = Response::builder()
            .status(StatusCode::CONTINUE)
            .body(())
            .unwrap();
        stream.send_informational(continue_response).unwrap();

        // Send final response
        let rsp = Response::builder().status(StatusCode::OK).body(()).unwrap();
        stream.send_response(rsp, true).unwrap();

        assert!(srv.next().await.is_none());
    };

    join(client, srv).await;
}

#[tokio::test]
async fn send_103_early_hints() {
    h2_support::trace_init!();
    let (io, mut client) = mock::new();

    let client = async move {
        let settings = client.assert_server_handshake().await;
        assert_default_settings!(settings);

        // Send a GET request
        client
            .send_frame(
                frames::headers(1)
                    .request("GET", "https://example.com/")
                    .eos(),
            )
            .await;

        // Expect 103 Early Hints response first
        client
            .recv_frame(frames::headers(1).response(StatusCode::EARLY_HINTS).field(
                "link",
                "</style.css>; rel=preload; as=style, </script.js>; rel=preload; as=script",
            ))
            .await;

        // Expect final response
        client
            .recv_frame(frames::headers(1).response(StatusCode::OK).eos())
            .await;
    };

    let srv = async move {
        let mut srv = server::handshake(io).await.expect("handshake");
        let (req, mut stream) = srv.next().await.unwrap().unwrap();

        assert_eq!(req.method(), &http::Method::GET);

        // Send 103 Early Hints informational response
        let early_hints_response = Response::builder()
            .status(StatusCode::EARLY_HINTS)
            .header(
                "link",
                "</style.css>; rel=preload; as=style, </script.js>; rel=preload; as=script",
            )
            .body(())
            .unwrap();
        stream.send_informational(early_hints_response).unwrap();

        // Send final response
        let rsp = Response::builder().status(StatusCode::OK).body(()).unwrap();
        stream.send_response(rsp, true).unwrap();

        assert!(srv.next().await.is_none());
    };

    join(client, srv).await;
}

#[tokio::test]
async fn send_multiple_informational_responses() {
    h2_support::trace_init!();
    let (io, mut client) = mock::new();

    let client = async move {
        let settings = client.assert_server_handshake().await;
        assert_default_settings!(settings);

        client
            .send_frame(frames::headers(1).request("POST", "https://example.com/"))
            .await;

        // Expect 100 Continue
        client
            .recv_frame(frames::headers(1).response(StatusCode::CONTINUE))
            .await;

        client
            .send_frame(frames::data(1, &b"request body"[..]).eos())
            .await;

        // Expect 103 Early Hints
        client
            .recv_frame(
                frames::headers(1)
                    .response(StatusCode::EARLY_HINTS)
                    .field("link", "</style.css>; rel=preload; as=style"),
            )
            .await;

        // Expect final response
        client
            .recv_frame(frames::headers(1).response(StatusCode::OK).eos())
            .await;
    };

    let srv = async move {
        let mut srv = server::handshake(io).await.expect("handshake");
        let (req, mut stream) = srv.next().await.unwrap().unwrap();

        assert_eq!(req.method(), &http::Method::POST);

        // Send 100 Continue
        let continue_response = Response::builder()
            .status(StatusCode::CONTINUE)
            .body(())
            .unwrap();
        stream.send_informational(continue_response).unwrap();

        // Send 103 Early Hints
        let early_hints_response = Response::builder()
            .status(StatusCode::EARLY_HINTS)
            .header("link", "</style.css>; rel=preload; as=style")
            .body(())
            .unwrap();
        stream.send_informational(early_hints_response).unwrap();

        // Send final response
        let rsp = Response::builder().status(StatusCode::OK).body(()).unwrap();
        stream.send_response(rsp, true).unwrap();

        assert!(srv.next().await.is_none());
    };

    join(client, srv).await;
}

#[tokio::test]
async fn invalid_informational_status_returns_error() {
    h2_support::trace_init!();
    let (io, mut client) = mock::new();

    let client = async move {
        let settings = client.assert_server_handshake().await;
        assert_default_settings!(settings);

        client
            .send_frame(
                frames::headers(1)
                    .request("GET", "https://example.com/")
                    .eos(),
            )
            .await;

        // Should only receive the final response since invalid informational response errors out
        client
            .recv_frame(frames::headers(1).response(StatusCode::OK).eos())
            .await;
    };

    let srv = async move {
        let mut srv = server::handshake(io).await.expect("handshake");
        let (req, mut stream) = srv.next().await.unwrap().unwrap();

        assert_eq!(req.method(), &http::Method::GET);

        // Try to send invalid informational response (200 is not 1xx)
        // This should return an error
        let invalid_response = Response::builder().status(StatusCode::OK).body(()).unwrap();
        let result = stream.send_informational(invalid_response);

        // Expect error for invalid status code
        assert!(result.is_err());
        let err_msg = format!("{}", result.unwrap_err());
        assert!(err_msg.contains("invalid informational status code"));

        // Send actual final response after error
        let rsp = Response::builder().status(StatusCode::OK).body(()).unwrap();
        stream.send_response(rsp, true).unwrap();

        assert!(srv.next().await.is_none());
    };

    join(client, srv).await;
}

#[tokio::test]
async fn client_poll_informational_responses_none() {
    h2_support::trace_init!();
    let (io, mut srv) = mock::new();

    let (sync_sender, sync_receiver) = tokio::sync::oneshot::channel::<()>();

    let srv = async move {
        let recv_settings = srv.assert_client_handshake().await;
        assert_default_settings!(recv_settings);

        srv.recv_frame(
            frames::headers(1)
                .request("GET", "https://example.com/")
                .eos(),
        )
        .await;

        // Send final response directly
        srv.send_frame(frames::headers(1).response(StatusCode::OK))
            .await;

        // The server may not close the stream immediately.
        // Let's simulate this by waiting from client.
        // Continue after the client received the response headers
        tokio::time::timeout(Duration::from_secs(4), sync_receiver)
            .await
            .expect("Client blocked on informational headers")
            .unwrap();
        srv.send_frame(frames::data(1, b"request body").eos()).await;
    };

    let client = async move {
        let (client, connection) = client::handshake(io).await.expect("handshake");

        let request = Request::builder()
            .method("GET")
            .uri("https://example.com/")
            .body(())
            .unwrap();

        let (mut response_future, _) = client
            .ready()
            .await
            .unwrap()
            .send_request(request, true)
            .unwrap();

        tokio::spawn(async move {
            connection.await.expect("connection error");
        });

        // Poll for informational responses
        loop {
            match poll_fn(|cx| response_future.poll_informational(cx)).await {
                Some(Ok(rsp)) => panic!("Unexpected informational response {:?}", rsp),
                Some(Err(e)) => panic!("Error polling informational: {:?}", e),
                None => break,
            }
        }
        // Let the server continue sending responses
        sync_sender.send(()).unwrap();

        // Get the final response
        let response = response_future.await.expect("response error");
        assert_eq!(response.status(), StatusCode::OK);
        let (_hdr, mut recv_stream) = response.into_parts();
        let data = recv_stream.data().await.unwrap().unwrap();
        assert_eq!("request body", data);
    };

    join(srv, client).await;
}

#[tokio::test]
async fn client_poll_informational_responses() {
    h2_support::trace_init!();
    let (io, mut srv) = mock::new();

    let srv = async move {
        let recv_settings = srv.assert_client_handshake().await;
        assert_default_settings!(recv_settings);

        srv.recv_frame(
            frames::headers(1)
                .request("GET", "https://example.com/")
                .eos(),
        )
        .await;

        // Send 103 Early Hints
        srv.send_frame(
            frames::headers(1)
                .response(StatusCode::EARLY_HINTS)
                .field("link", "</style.css>; rel=preload"),
        )
        .await;

        // Send final response
        srv.send_frame(frames::headers(1).response(StatusCode::OK).eos())
            .await;
    };

    let client = async move {
        let (client, connection) = client::handshake(io).await.expect("handshake");

        let request = Request::builder()
            .method("GET")
            .uri("https://example.com/")
            .body(())
            .unwrap();

        let (mut response_future, _) = client
            .ready()
            .await
            .unwrap()
            .send_request(request, true)
            .unwrap();

        let conn_fut = async move {
            connection.await.expect("connection error");
        };

        let response_fut = async move {
            // Poll for informational responses
            loop {
                match poll_fn(|cx| response_future.poll_informational(cx)).await {
                    Some(Ok(info_response)) => {
                        assert_eq!(info_response.status(), StatusCode::EARLY_HINTS);
                        assert_eq!(
                            info_response.headers().get("link").unwrap(),
                            "</style.css>; rel=preload"
                        );
                        break;
                    }
                    Some(Err(e)) => panic!("Error polling informational: {:?}", e),
                    None => break,
                }
            }

            // Get the final response
            let response = response_future.await.expect("response error");
            assert_eq!(response.status(), StatusCode::OK);
        };

        join(conn_fut, response_fut).await;
    };

    join(srv, client).await;
}

#[tokio::test]
async fn client_resets_stream_when_informational_buffer_is_full() {
    assert_informational_overflow(17, 0, client::Builder::new()).await;
}

#[tokio::test]
async fn client_resets_stream_when_informational_byte_budget_is_exceeded() {
    assert_informational_overflow(3, 400 * 1024, client::Builder::new()).await;
}

#[tokio::test]
async fn client_uses_lower_header_list_size_for_informational_byte_budget() {
    let mut builder = client::Builder::new();
    builder.max_header_list_size(4 * 1024);
    assert_informational_overflow(3, 1500, builder).await;
}

async fn assert_informational_overflow(
    response_count: usize,
    value_size: usize,
    builder: client::Builder,
) {
    let (io, mut srv) = mock::new();
    let (reset_sent, reset_received) = tokio::sync::oneshot::channel();

    let srv = async move {
        srv.assert_client_handshake().await;
        srv.recv_frame(
            frames::headers(1)
                .request("GET", "https://example.com/")
                .eos(),
        )
        .await;

        for _ in 0..response_count {
            let mut headers = frames::headers(1).response(StatusCode::EARLY_HINTS);
            if value_size > 0 {
                headers = headers.field("x-hint", "a".repeat(value_size));
            }
            srv.send_frame(headers).await;
        }

        srv.recv_frame(frames::reset(1).reason(h2::Reason::ENHANCE_YOUR_CALM))
            .await;
        reset_sent.send(()).unwrap();
    };

    let client = async move {
        let (client, connection) = builder.handshake::<_, bytes::Bytes>(io).await.unwrap();
        let request = Request::get("https://example.com/").body(()).unwrap();
        let (response, _) = client
            .ready()
            .await
            .unwrap()
            .send_request(request, true)
            .unwrap();

        join(connection, async move {
            reset_received.await.unwrap();
            assert_eq!(
                response.await.unwrap_err().reason(),
                Some(h2::Reason::ENHANCE_YOUR_CALM)
            );
        })
        .await
        .0
        .unwrap();
    };

    join(srv, client).await;
}

#[tokio::test]
async fn informational_responses_with_body_streaming() {
    h2_support::trace_init!();
    let (io, mut client) = mock::new();

    let client = async move {
        let settings = client.assert_server_handshake().await;
        assert_default_settings!(settings);

        client
            .send_frame(frames::headers(1).request("POST", "https://example.com/"))
            .await;

        // Expect 100 Continue
        client
            .recv_frame(frames::headers(1).response(StatusCode::CONTINUE))
            .await;

        client.send_frame(frames::data(1, &b"chunk1"[..])).await;

        // Expect 103 Early Hints while still receiving body
        client
            .recv_frame(
                frames::headers(1)
                    .response(StatusCode::EARLY_HINTS)
                    .field("link", "</resource.js>; rel=preload"),
            )
            .await;

        client
            .send_frame(frames::data(1, &b"chunk2"[..]).eos())
            .await;

        // Expect final response with streaming body
        client
            .recv_frame(frames::headers(1).response(StatusCode::OK))
            .await;

        client
            .recv_frame(frames::data(1, &b"response data"[..]).eos())
            .await;
    };

    let srv = async move {
        let mut srv = server::handshake(io).await.expect("handshake");
        let (req, mut stream) = srv.next().await.unwrap().unwrap();

        assert_eq!(req.method(), &http::Method::POST);

        // Send 100 Continue
        let continue_response = Response::builder()
            .status(StatusCode::CONTINUE)
            .body(())
            .unwrap();
        stream.send_informational(continue_response).unwrap();

        // Send 103 Early Hints while processing
        let early_hints_response = Response::builder()
            .status(StatusCode::EARLY_HINTS)
            .header("link", "</resource.js>; rel=preload")
            .body(())
            .unwrap();
        stream.send_informational(early_hints_response).unwrap();

        // Send final response with body
        let rsp = Response::builder().status(StatusCode::OK).body(()).unwrap();
        let mut send_stream = stream.send_response(rsp, false).unwrap();

        send_stream.send_data("response data".into(), true).unwrap();

        assert!(srv.next().await.is_none());
    };

    join(client, srv).await;
}
