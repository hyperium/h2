use futures::StreamExt;
use h2_support::prelude::*;

async fn start_client_handshake(srv: &mut mock::Handle) {
    srv.send_frame(frames::settings()).await;
    srv.read_preface().await.unwrap();

    let settings = assert_settings!(srv.next().await.unwrap().unwrap());
    assert_default_settings!(settings);
    srv.send_frame(frames::settings_ack()).await;
}

async fn next_non_ack_frame(srv: &mut mock::Handle) -> h2::frame::Frame {
    loop {
        let frame = srv.next().await.expect("unexpected EOF").unwrap();
        if matches!(&frame, h2::frame::Frame::Settings(settings) if settings.is_ack()) {
            continue;
        }
        return frame;
    }
}

async fn recv_eof_ignoring_settings_ack(srv: &mut mock::Handle) {
    loop {
        match srv.next().await {
            Some(Ok(h2::frame::Frame::Settings(settings))) if settings.is_ack() => continue,
            None => return,
            frame => panic!("expected EOF; actual={:?}", frame),
        }
    }
}

#[tokio::test]
async fn client_graceful_shutdown_finishes_active_stream() {
    h2_support::trace_init!();
    let (io, mut srv) = mock::new();

    let srv = async move {
        start_client_handshake(&mut srv).await;
        assert_frame_eq(
            next_non_ack_frame(&mut srv).await,
            frames::headers(1)
                .request("GET", "https://example.com/")
                .eos(),
        );
        assert_frame_eq(next_non_ack_frame(&mut srv).await, frames::go_away(0));
        srv.send_frame(frames::headers(1).response(200).eos()).await;
        recv_eof_ignoring_settings_ack(&mut srv).await;
    };

    let client = async move {
        let (mut client, mut conn) = client::handshake(io).await.unwrap();
        let (response, _) = client
            .send_request(Request::get("https://example.com/").body(()).unwrap(), true)
            .unwrap();

        conn.graceful_shutdown();
        let response =
            tokio::time::timeout(std::time::Duration::from_secs(2), conn.drive(response))
                .await
                .expect("response did not complete")
                .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        drop(response);
        tokio::time::timeout(std::time::Duration::from_secs(2), conn)
            .await
            .expect("client connection did not close after stream completion")
            .unwrap();
    };

    join(srv, client).await;
}

#[tokio::test]
async fn client_graceful_shutdown_preserves_request_body() {
    h2_support::trace_init!();
    let (io, mut srv) = mock::new();

    let srv = async move {
        start_client_handshake(&mut srv).await;
        assert_frame_eq(
            next_non_ack_frame(&mut srv).await,
            frames::headers(1).request("POST", "https://example.com/"),
        );
        assert_frame_eq(next_non_ack_frame(&mut srv).await, frames::data(1, "first"));
        assert_frame_eq(
            next_non_ack_frame(&mut srv).await,
            frames::data(1, "second").eos(),
        );
        assert_frame_eq(next_non_ack_frame(&mut srv).await, frames::go_away(0));
        srv.send_frame(frames::headers(1).response(200).eos()).await;
        recv_eof_ignoring_settings_ack(&mut srv).await;
    };

    let client = async move {
        let (mut client, mut conn) = client::handshake(io).await.unwrap();
        let (response, mut send_stream) = client
            .send_request(
                Request::post("https://example.com/").body(()).unwrap(),
                false,
            )
            .unwrap();
        send_stream.send_data("first".into(), false).unwrap();

        conn.graceful_shutdown();
        send_stream.send_data("second".into(), true).unwrap();

        let response = conn.drive(response).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        drop(response);
        conn.await.unwrap();
    };

    join(srv, client).await;
}

#[tokio::test]
async fn client_graceful_shutdown_reports_processed_push_stream() {
    h2_support::trace_init!();
    let (io, mut srv) = mock::new();

    let srv = async move {
        start_client_handshake(&mut srv).await;
        assert_frame_eq(
            next_non_ack_frame(&mut srv).await,
            frames::headers(1)
                .request("GET", "https://example.com/")
                .eos(),
        );
        srv.send_frame(frames::push_promise(1, 2).request("GET", "https://example.com/pushed"))
            .await;
        assert_frame_eq(next_non_ack_frame(&mut srv).await, frames::go_away(2));
        srv.send_frame(frames::headers(1).response(200).eos()).await;
        srv.send_frame(frames::headers(2).response(200).eos()).await;
        recv_eof_ignoring_settings_ack(&mut srv).await;
    };

    let client = async move {
        let (mut client, mut conn) = client::handshake(io).await.unwrap();
        let (mut response, _) = client
            .send_request(Request::get("https://example.com/").body(()).unwrap(), true)
            .unwrap();
        let mut pushes = response.push_promises();
        let push = conn.drive(pushes.push_promise()).await.unwrap().unwrap();
        let (_, pushed_response) = push.into_parts();

        conn.graceful_shutdown();
        let (response, pushed_response) = conn.drive(join(response, pushed_response)).await;
        assert_eq!(response.unwrap().status(), StatusCode::OK);
        assert_eq!(pushed_response.unwrap().status(), StatusCode::OK);
        conn.await.unwrap();
    };

    join(srv, client).await;
}

#[tokio::test]
async fn client_graceful_shutdown_counts_cancelled_push_as_processed() {
    h2_support::trace_init!();
    let (io, mut srv) = mock::new();

    let srv = async move {
        start_client_handshake(&mut srv).await;
        assert_frame_eq(
            next_non_ack_frame(&mut srv).await,
            frames::headers(1)
                .request("GET", "https://example.com/")
                .eos(),
        );
        srv.send_frame(frames::push_promise(1, 2).request("GET", "https://example.com/pushed"))
            .await;
        assert_frame_eq(
            next_non_ack_frame(&mut srv).await,
            frames::reset(2).cancel(),
        );
        assert_frame_eq(next_non_ack_frame(&mut srv).await, frames::go_away(2));
        srv.send_frame(frames::headers(1).response(200).eos()).await;
        recv_eof_ignoring_settings_ack(&mut srv).await;
    };

    let client = async move {
        let (mut client, mut conn) = client::handshake(io).await.unwrap();
        let (mut response, _) = client
            .send_request(Request::get("https://example.com/").body(()).unwrap(), true)
            .unwrap();
        let mut pushes = response.push_promises();
        let push = conn.drive(pushes.push_promise()).await.unwrap().unwrap();
        let (_, pushed_response) = push.into_parts();
        drop(pushes);
        drop(pushed_response);

        conn.graceful_shutdown();
        let response = conn.drive(response).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        drop(response);
        conn.await.unwrap();
    };

    join(srv, client).await;
}

#[tokio::test]
async fn client_graceful_shutdown_rejects_new_requests() {
    h2_support::trace_init!();
    let (io, mut srv) = mock::new();

    let srv = async move {
        start_client_handshake(&mut srv).await;
        assert_frame_eq(next_non_ack_frame(&mut srv).await, frames::go_away(0));
        recv_eof_ignoring_settings_ack(&mut srv).await;
    };

    let client = async move {
        let (mut client, mut conn) = client::handshake(io).await.unwrap();
        conn.graceful_shutdown();

        let request = Request::get("https://example.com/").body(()).unwrap();
        let send_error = client.send_request(request, true).unwrap_err();
        assert!(send_error.is_connection_shutting_down());

        let ready_error = client.ready().await.unwrap_err();
        assert!(ready_error.is_connection_shutting_down());

        conn.await.unwrap();
    };

    join(srv, client).await;
}

#[tokio::test]
async fn server_graceful_shutdown_reports_last_client_stream_id() {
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
        assert_frame_eq(
            next_non_ack_frame(&mut client).await,
            frames::go_away(2147483647),
        );
        assert_frame_eq(
            next_non_ack_frame(&mut client).await,
            frames::ping(frame::Ping::SHUTDOWN),
        );
        assert_frame_eq(
            next_non_ack_frame(&mut client).await,
            frames::headers(1).response(200).eos(),
        );
        client
            .send_frame(frames::ping(frame::Ping::SHUTDOWN).pong())
            .await;
        assert_frame_eq(next_non_ack_frame(&mut client).await, frames::go_away(1));
        client.recv_eof().await;
    };

    let server = async move {
        let mut server = server::handshake(io).await.unwrap();
        let (_, mut stream) = server.next().await.unwrap().unwrap();
        server.graceful_shutdown();
        stream
            .send_response(Response::builder().status(200).body(()).unwrap(), true)
            .unwrap();
        assert!(server.next().await.is_none());
    };

    join(client, server).await;
}

#[tokio::test]
async fn client_graceful_shutdown_is_idempotent_and_closes_when_idle() {
    h2_support::trace_init!();
    let (io, mut srv) = mock::new();

    let srv = async move {
        start_client_handshake(&mut srv).await;
        assert_frame_eq(next_non_ack_frame(&mut srv).await, frames::go_away(0));
        recv_eof_ignoring_settings_ack(&mut srv).await;
    };

    let client = async move {
        let (_client, mut conn) = client::handshake(io).await.unwrap();
        conn.graceful_shutdown();
        conn.graceful_shutdown();
        tokio::time::timeout(std::time::Duration::from_secs(1), conn)
            .await
            .expect("client connection did not close while idle")
            .unwrap();
    };

    join(srv, client).await;
}

#[tokio::test]
async fn client_graceful_shutdown_does_not_wait_for_peer_settings() {
    h2_support::trace_init!();
    let (io, mut srv) = mock::new();

    let srv = async move {
        srv.read_preface().await.unwrap();
        let settings = assert_settings!(srv.next().await.unwrap().unwrap());
        assert_default_settings!(settings);

        loop {
            match next_non_ack_frame(&mut srv).await {
                h2::frame::Frame::GoAway(frame) => {
                    assert_eq!(frame.last_stream_id(), h2::frame::StreamId::ZERO);
                    assert_eq!(frame.reason(), Reason::NO_ERROR);
                    break;
                }
                h2::frame::Frame::Reset(_) => continue,
                frame => panic!("unexpected frame before GOAWAY: {:?}", frame),
            }
        }

        recv_eof_ignoring_settings_ack(&mut srv).await;
    };

    let client = async move {
        let mut builder = client::Builder::new();
        builder.initial_max_send_streams(0);
        let (mut client, mut conn) = builder.handshake::<_, Bytes>(io).await.unwrap();
        let (response, _send_stream) = client
            .send_request(Request::get("https://example.com/").body(()).unwrap(), true)
            .unwrap();

        conn.graceful_shutdown();
        tokio::time::timeout(std::time::Duration::from_secs(2), conn)
            .await
            .expect("client waited for peer SETTINGS before GOAWAY")
            .unwrap();
        drop(response);
    };

    join(srv, client).await;
}
