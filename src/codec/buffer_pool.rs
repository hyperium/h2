//! Buffers of connections that went idle, kept for connections that become
//! busy.
//!
//! A connection holds its read and write buffers only while it has something
//! to read or write. When it goes idle, it gives them back here, and the next
//! connection on the same thread that needs a buffer takes one from here: the
//! buffers in use follow the connections that are busy at the same time, not
//! all connections, without an allocation each time a connection wakes up.

use bytes::BytesMut;
use std::cell::RefCell;

/// Buffers kept per thread, for each kind.
const MAX_POOLED: usize = 32;

#[derive(Clone, Copy, Debug)]
pub(super) enum BufferKind {
    Read,
    Write,
}

impl BufferKind {
    /// The capacity a buffer of this kind is taken with.
    pub(super) fn capacity(self) -> usize {
        match self {
            BufferKind::Read => 8 * 1024,
            BufferKind::Write => 16 * 1024,
        }
    }
}

thread_local! {
    static READ: RefCell<Vec<BytesMut>> = const { RefCell::new(Vec::new()) };
    static WRITE: RefCell<Vec<BytesMut>> = const { RefCell::new(Vec::new()) };
}

fn with_pool<R>(kind: BufferKind, f: impl FnOnce(&mut Vec<BytesMut>) -> R) -> Option<R> {
    let pool = match kind {
        BufferKind::Read => &READ,
        BufferKind::Write => &WRITE,
    };
    // Not available while the thread is being torn down: then buffers are
    // allocated and freed as usual.
    pool.try_with(|p| f(&mut p.borrow_mut())).ok()
}

/// A buffer of at least `kind.capacity()`, empty.
pub(super) fn take(kind: BufferKind) -> BytesMut {
    with_pool(kind, |p| p.pop())
        .flatten()
        .unwrap_or_else(|| BytesMut::with_capacity(kind.capacity()))
}

/// Keeps a buffer for later, emptied, or frees it.
///
/// Only buffers that share their memory with nothing else are kept. Buffers
/// that grew much beyond the kind's capacity are freed rather than kept.
pub(super) fn give(kind: BufferKind, mut buf: BytesMut) {
    buf.clear();
    // Frames decoded from a read buffer are split off from it and share its
    // allocation. Such a buffer must not be kept: it would keep the frames'
    // memory alive while it waits in the pool. `try_reclaim` alone does not
    // tell: it succeeds without looking at the other users when what is left
    // past the frames is already large enough, which is the case once the
    // buffer grew for a large frame.
    //
    // Freezing a buffer that was never split allocates a small shared header
    // once; the buffer keeps it from then on, so buffers going round the
    // pool are not allocated again.
    let shared = buf.freeze();
    if !shared.is_unique() {
        return;
    }
    let mut buf = BytesMut::from(shared);
    // Unique: moves what is left back to the start of the allocation.
    if !buf.try_reclaim(kind.capacity()) || buf.capacity() > 4 * kind.capacity() {
        return;
    }
    with_pool(kind, |p| {
        if p.len() < MAX_POOLED {
            p.push(buf);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pooled(kind: BufferKind) -> usize {
        with_pool(kind, |p| p.len()).unwrap()
    }

    #[test]
    fn given_buffer_is_taken_again() {
        let buf = take(BufferKind::Write);
        assert!(buf.capacity() >= BufferKind::Write.capacity());
        let ptr = buf.as_ptr();
        give(BufferKind::Write, buf);
        assert_eq!(pooled(BufferKind::Write), 1);

        let again = take(BufferKind::Write);
        assert_eq!(again.as_ptr(), ptr);
        assert!(again.is_empty());
        assert_eq!(pooled(BufferKind::Write), 0);
    }

    #[test]
    fn shared_buffer_is_not_kept() {
        let mut buf = take(BufferKind::Read);
        buf.extend_from_slice(b"frame");
        // A decoded frame still uses the buffer's memory.
        let frame = buf.split();
        give(BufferKind::Read, buf);
        assert_eq!(pooled(BufferKind::Read), 0);
        assert_eq!(&frame[..], b"frame");
    }

    #[test]
    fn buffer_shared_past_its_capacity_is_not_kept() {
        // The buffer grew for a large frame: what is left past the frame is
        // as large as a new buffer, but still the frame's allocation.
        let mut buf = BytesMut::with_capacity(4 * BufferKind::Read.capacity());
        buf.extend_from_slice(&[7; 2 * 8 * 1024]);
        let frame = buf.split();
        assert!(buf.capacity() >= BufferKind::Read.capacity());
        give(BufferKind::Read, buf);
        assert_eq!(pooled(BufferKind::Read), 0);
        assert_eq!(frame.len(), 2 * 8 * 1024);
    }

    #[test]
    fn buffer_is_kept_once_its_frames_are_gone() {
        let mut buf = take(BufferKind::Read);
        buf.extend_from_slice(b"frame");
        drop(buf.split());
        give(BufferKind::Read, buf);
        assert_eq!(pooled(BufferKind::Read), 1);
        assert!(take(BufferKind::Read).capacity() >= BufferKind::Read.capacity());
    }

    #[test]
    fn grown_buffer_is_not_kept() {
        let mut buf = take(BufferKind::Read);
        buf.reserve(8 * BufferKind::Read.capacity());
        give(BufferKind::Read, buf);
        assert_eq!(pooled(BufferKind::Read), 0);
    }

    #[test]
    fn pool_is_bounded() {
        let bufs: Vec<_> = (0..MAX_POOLED + 5)
            .map(|_| BytesMut::with_capacity(BufferKind::Write.capacity()))
            .collect();
        for buf in bufs {
            give(BufferKind::Write, buf);
        }
        assert_eq!(pooled(BufferKind::Write), MAX_POOLED);
    }
}
