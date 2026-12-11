use crate::error::Reason;
use crate::frame::{self, Pseudo, StreamId};
use crate::proto::{Error, Open};

use http::HeaderMap;

use std::fmt;

/// Either a Client or a Server
pub(crate) trait Peer: fmt::Debug + Clone + Copy {
    /// Message type polled from the transport
    type Poll: fmt::Debug;
    type GracefulShutdownState: fmt::Debug + Default;
    const NAME: &'static str;
    const IS_SERVER: bool;

    fn mark_graceful_shutdown(state: &mut Self::GracefulShutdownState);
    fn graceful_shutdown_started(state: &Self::GracefulShutdownState) -> bool;

    fn convert_poll_message(
        pseudo: Pseudo,
        fields: HeaderMap,
        stream_id: StreamId,
    ) -> Result<Self::Poll, Error>;

    fn is_local_init(id: StreamId) -> bool {
        assert!(!id.is_zero());
        Self::IS_SERVER == id.is_server_initiated()
    }

    fn ensure_can_open(id: StreamId, mode: Open) -> Result<(), Error> {
        if Self::IS_SERVER {
            if mode.is_push_promise() || !id.is_client_initiated() {
                proto_err!(conn: "cannot open stream {:?} - not client initiated", id);
                return Err(Error::library_go_away(Reason::PROTOCOL_ERROR));
            }
        } else if !mode.is_push_promise() || !id.is_server_initiated() {
            proto_err!(conn: "cannot open stream {:?} - not server initiated", id);
            return Err(Error::library_go_away(Reason::PROTOCOL_ERROR));
        }

        Ok(())
    }

    fn go_away(last_stream_id: StreamId, reason: Reason) -> frame::GoAway {
        frame::GoAway::new(Self::valid_go_away_id(last_stream_id), reason)
    }

    fn go_away_with_debug_data(
        last_stream_id: StreamId,
        reason: Reason,
        debug_data: bytes::Bytes,
    ) -> frame::GoAway {
        frame::GoAway::with_debug_data(Self::valid_go_away_id(last_stream_id), reason, debug_data)
    }

    fn valid_go_away_id(id: StreamId) -> StreamId {
        if Self::IS_SERVER || id.is_zero() || id.is_server_initiated() {
            id
        } else {
            tracing::warn!(?id, "invalid client GOAWAY Last-Stream-ID; using zero");
            StreamId::ZERO
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Peer;
    use crate::error::Reason;
    use crate::frame::StreamId;

    #[test]
    fn client_go_away_rejects_client_initiated_last_stream_id() {
        let frame = <crate::client::Peer as Peer>::go_away(StreamId::from(1), Reason::NO_ERROR);

        assert_eq!(frame.last_stream_id(), StreamId::ZERO);
        assert_eq!(frame.reason(), Reason::NO_ERROR);
    }

    #[test]
    fn client_go_away_preserves_server_initiated_last_stream_id() {
        let frame = <crate::client::Peer as Peer>::go_away(StreamId::from(2), Reason::NO_ERROR);

        assert_eq!(frame.last_stream_id(), StreamId::from(2));
    }

    #[test]
    fn server_go_away_preserves_client_initiated_last_stream_id() {
        let frame = <crate::server::Peer as Peer>::go_away(StreamId::from(1), Reason::NO_ERROR);

        assert_eq!(frame.last_stream_id(), StreamId::from(1));
    }
}
