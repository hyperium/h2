//! Wiping of received bytes before their memory is freed.
//!
//! A header block can carry credentials (an `authorization` value, a cookie, a
//! token in `:path`), and so can a DATA payload. The read buffer the frames are
//! cut from, each frame, the HPACK dynamic table's entries and the DATA payloads
//! all live in blocks of memory that are returned to the allocator when the last
//! view of them is dropped, with the peer's bytes still in them.
//!
//! With the `zeroize` feature enabled, every byte read from the peer is
//! overwritten before its block is released:
//!
//! - a buffer holding a peer's bytes (the read buffer, a frame, a header block,
//!   the Huffman scratch) is a [`WipingBuf`]: its bytes are wiped when it is
//!   dropped, when it skips or cuts bytes, and when it grows into a new block
//!   (the old block is wiped before it is freed);
//! - what outlives the frame (a header value, a DATA payload) is copied once by
//!   [`hold`] into a block that wipes itself when the last `Bytes` sharing it is
//!   dropped, and the bytes it was copied from are wiped.
//!
//! Without the feature, [`wipe`] does nothing and [`hold`] freezes the buffer
//! in place, so behavior and allocations are the same as without this module.

use std::fmt;
use std::ops::{Deref, DerefMut};

use bytes::{Buf, Bytes, BytesMut};

/// Overwrites `bytes` with zeros.
#[cfg(feature = "zeroize")]
#[inline]
pub(crate) fn wipe(bytes: &mut [u8]) {
    zeroize::Zeroize::zeroize(bytes);
}

/// Does nothing: the `zeroize` feature is disabled.
#[cfg(not(feature = "zeroize"))]
#[inline(always)]
pub(crate) fn wipe(_bytes: &mut [u8]) {}

/// A block holding a copy of a peer's bytes; wiped before it is freed.
#[cfg(feature = "zeroize")]
struct Wiped(Box<[u8]>);

#[cfg(feature = "zeroize")]
impl AsRef<[u8]> for Wiped {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

#[cfg(feature = "zeroize")]
impl Drop for Wiped {
    fn drop(&mut self) {
        wipe(&mut self.0[..]);
    }
}

/// Turns `src` into `Bytes` that can outlive the buffer it was cut from.
///
/// The bytes are copied into a block that wipes itself when the last `Bytes`
/// sharing it is dropped, and `src` is wiped as it is dropped here.
#[cfg(feature = "zeroize")]
pub(crate) fn hold(src: WipingBuf) -> Bytes {
    if src.is_empty() {
        return Bytes::new();
    }
    Bytes::from_owner(Wiped(Box::from(&src[..])))
}

/// Turns `src` into `Bytes` without copying.
#[cfg(not(feature = "zeroize"))]
pub(crate) fn hold(src: WipingBuf) -> Bytes {
    src.into_inner().freeze()
}

/// A `BytesMut` holding a peer's bytes, wiped before any of them leave its view.
pub(crate) struct WipingBuf(BytesMut);

impl WipingBuf {
    pub(crate) fn with_capacity(capacity: usize) -> WipingBuf {
        WipingBuf(BytesMut::with_capacity(capacity))
    }

    /// Hands the view over unwiped: the caller takes on wiping it.
    pub(crate) fn into_inner(mut self) -> BytesMut {
        std::mem::take(&mut self.0)
    }

    /// Makes room for at least `additional` more bytes.
    ///
    /// With the `zeroize` feature, when that takes a new block, the bytes are
    /// copied into it and the old view is wiped before it is released
    /// (`BytesMut::reserve` would free or reuse the old block with the bytes
    /// still in it).
    pub(crate) fn reserve(&mut self, additional: usize) {
        if self.0.capacity() - self.0.len() >= additional {
            return;
        }
        if cfg!(feature = "zeroize") {
            let mut grown = BytesMut::with_capacity(self.0.len() + additional);
            grown.extend_from_slice(&self.0);
            wipe(&mut self.0[..]);
            self.0 = grown;
        } else {
            self.0.reserve(additional);
        }
    }

    /// Appends `src`, growing through [`reserve`](Self::reserve).
    pub(crate) fn extend_from_slice(&mut self, src: &[u8]) {
        self.reserve(src.len());
        self.0.extend_from_slice(src);
    }

    /// Skips the first `cnt` bytes, wiping them.
    pub(crate) fn advance(&mut self, cnt: usize) {
        wipe(&mut self.0[..cnt]);
        self.0.advance(cnt);
    }

    /// Cuts the view to `len` bytes, wiping what is cut.
    pub(crate) fn truncate(&mut self, len: usize) {
        if len < self.0.len() {
            wipe(&mut self.0[len..]);
            self.0.truncate(len);
        }
    }

    /// Splits off the first `at` bytes as a view that wipes itself.
    pub(crate) fn split_to(&mut self, at: usize) -> WipingBuf {
        WipingBuf(self.0.split_to(at))
    }

    /// Splits off the bytes from `at` on as a view that wipes itself.
    pub(crate) fn split_off(&mut self, at: usize) -> WipingBuf {
        WipingBuf(self.0.split_off(at))
    }
}

impl From<BytesMut> for WipingBuf {
    fn from(src: BytesMut) -> WipingBuf {
        WipingBuf(src)
    }
}

impl Deref for WipingBuf {
    type Target = BytesMut;

    fn deref(&self) -> &BytesMut {
        &self.0
    }
}

impl DerefMut for WipingBuf {
    fn deref_mut(&mut self) -> &mut BytesMut {
        &mut self.0
    }
}

impl fmt::Debug for WipingBuf {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.0, f)
    }
}

impl Drop for WipingBuf {
    fn drop(&mut self) {
        wipe(&mut self.0[..]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &[u8] = b"authorization: Bearer sk-wipe-test-0123456789";

    #[test]
    fn hold_keeps_the_bytes() {
        let held = hold(WipingBuf::from(BytesMut::from(SECRET)));
        assert_eq!(&held[..], SECRET);
        assert!(hold(WipingBuf::with_capacity(0)).is_empty());
    }

    #[test]
    fn wipe_zeroes_only_with_the_feature() {
        let mut bytes = SECRET.to_vec();
        wipe(&mut bytes);
        if cfg!(feature = "zeroize") {
            assert!(bytes.iter().all(|b| *b == 0));
        } else {
            assert_eq!(&bytes[..], SECRET);
        }
    }

    #[test]
    fn advance_and_truncate_keep_the_view_they_are_asked_for() {
        let mut buf = WipingBuf::from(BytesMut::from(SECRET));
        buf.advance(15);
        buf.truncate(6);
        assert_eq!(&buf[..], b"Bearer");
        buf.truncate(10);
        assert_eq!(&buf[..], b"Bearer");
    }

    #[test]
    fn reserve_and_extend_keep_the_bytes_when_they_move() {
        let mut buf = WipingBuf::with_capacity(8);
        buf.extend_from_slice(&SECRET[..8]);
        buf.extend_from_slice(&SECRET[8..]);
        assert_eq!(&buf[..], SECRET);
        let before = buf.as_ptr();
        buf.reserve(0);
        assert_eq!(buf.as_ptr(), before);
    }

    #[test]
    fn splits_are_views_of_the_same_bytes() {
        let mut buf = WipingBuf::from(BytesMut::from(SECRET));
        let mut head = buf.split_to(13);
        let tail = head.split_off(5);
        assert_eq!(&head[..], b"autho");
        assert_eq!(&tail[..], b"rization");
        assert_eq!(&buf[..], &SECRET[13..]);
        assert_eq!(&buf.into_inner()[..], &SECRET[13..]);
    }
}
