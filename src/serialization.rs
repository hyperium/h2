//! Labels describing the bytes a connection writes.
//!
//! A connection configured with a [`Labels`] sink (see
//! [`client::Builder::labels`](crate::client::Builder::labels) and
//! [`server::Builder::labels`](crate::server::Builder::labels)) reports, in
//! the order it encodes them, which stream each run of encoded bytes belongs
//! to, whether the run is DATA payload or framing, and when a stream's last
//! frame is encoded. The labels describe encoded bytes, not socket progress:
//! the bytes are reported when they are placed in the write buffer, in the
//! same order they will be written to the I/O.
//!
//! On a client, a sink also enables *sealed values*: a request header value
//! marked [sensitive](http::HeaderValue::set_sensitive), and each range of
//! `:path` listed in a [`SealedPath`] request extension, is not encoded at
//! all. Its length is counted in the frame header and the HPACK string length,
//! and [`Labels::sealed`] reports where its bytes belong, so that a layer below
//! h2 (for example one that holds the credential) can write them in place.
//!
//! Every call is synchronous and infallible.

use std::fmt;

/// A connection's label sink.
///
/// `stream_id` is the identifier of the stream the frame belongs to; 0 is the
/// connection itself.
pub trait Labels: Send + Sync + fmt::Debug {
    /// `len` bytes (never 0) were encoded for `stream_id`.
    ///
    /// `payload` is true for DATA frame payload, and false for everything
    /// else: frame headers, header blocks, padding, RST_STREAM. Frames that
    /// concern a stream but are not part of its message (WINDOW_UPDATE,
    /// PRIORITY) are reported on stream 0.
    fn span(&self, stream_id: u32, payload: bool, len: usize);

    /// Bytes `offset..offset + len` of sealed value `slot` of `stream_id`
    /// belong at this point of the output. Nothing was encoded for them, but
    /// the frame's length counts them.
    fn sealed(&self, stream_id: u32, slot: u32, offset: u32, len: u32);

    /// The last frame of `stream_id` was encoded: END_STREAM (`None`) or
    /// RST_STREAM (`Some(reason)`).
    fn end(&self, stream_id: u32, failed: Option<u32>);
}

/// Request extension (client): the ranges of `:path` that are sealed values.
///
/// Each entry is `(offset, len)` into the path as supplied, ascending and not
/// overlapping. The path holds `len` placeholder bytes at each range, and none
/// of them are encoded. The ranges are slots 0, 1, 2, ... in order.
///
/// On a connection with a [`Labels`] sink, a header value marked sensitive is a
/// sealed value as well: it is encoded as a never-indexed literal without
/// Huffman coding, its length is written, and its bytes are not. Header value
/// slots are numbered in encoding order after the path's.
///
/// The extension is ignored on a connection without a sink.
#[derive(Clone, Debug, Default)]
pub struct SealedPath(pub Vec<(u32, u32)>);

/// One sealed place in an encoded header block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Mark {
    /// Index into the block's encoded bytes (the sealed bytes themselves are not there).
    pub(crate) at: usize,
    pub(crate) slot: u32,
    /// The first byte of the slot not yet placed in a frame.
    pub(crate) offset: u32,
    /// Bytes of the slot still to place.
    pub(crate) len: u32,
}

/// What the header encoder seals in the block it is encoding.
#[derive(Debug, Default)]
pub(crate) struct Seal {
    /// The connection has a sink: sensitive values are sealed.
    pub(crate) on: bool,
    /// The spans of `:path` for the block being encoded.
    pub(crate) path: Vec<(u32, u32)>,
    /// The marks of the block being encoded, ascending.
    pub(crate) marks: Vec<Mark>,
    next_slot: u32,
    /// Where the block being encoded starts in the encoder's buffer.
    pub(crate) base: usize,
}

impl Seal {
    /// Starts a block.
    pub(crate) fn begin(&mut self, path: Vec<(u32, u32)>) {
        self.path = path;
        self.marks.clear();
        self.next_slot = 0;
    }
    /// A sealed value of `len` bytes belongs at `at` of the block.
    pub(crate) fn mark(&mut self, at: usize, len: usize) {
        if len == 0 {
            return;
        }
        self.marks.push(Mark {
            at,
            slot: self.next_slot,
            offset: 0,
            len: len as u32,
        });
        self.next_slot += 1;
    }
    /// The block's marks, leaving none (and no memory when there were none).
    pub(crate) fn take(&mut self) -> Vec<Mark> {
        self.path = Vec::new();
        std::mem::take(&mut self.marks)
    }
}

/// One run of a header frame's payload as it was placed in the frame, in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Segment {
    /// Encoded bytes (the frame head included in the first).
    Bytes(usize),
    /// Sealed bytes: counted by the frame's length, absent from the buffer.
    Sealed { slot: u32, offset: u32, len: u32 },
}
