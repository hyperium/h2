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
///
/// `split` tells whether frames were split off from the buffer since it was
/// taken. Only then can it share its memory, and only then is that checked:
/// the check costs a small allocation on a buffer that was never split.
pub(super) fn give(kind: BufferKind, mut buf: BytesMut, split: bool) {
    buf.clear();
    if split {
        // Frames split off from a read buffer share its allocation. Such a
        // buffer must not be kept: it would keep the frames' memory alive
        // while it waits in the pool. `BytesMut::try_reclaim` does not tell:
        // it succeeds without looking at the other users when the space left
        // past the frames is already large enough.
        let frozen = buf.freeze();
        if !frozen.is_unique() {
            return;
        }
        buf = BytesMut::from(frozen);
        // Unique: take the whole allocation back, from its start. The
        // capacity of a split buffer counts only the space past the frames,
        // which can be a small part of a large allocation. Asking for more
        // room than that moves the empty buffer back to the start of its
        // allocation, if it is not there already.
        let _ = buf.try_reclaim(buf.capacity() + 1);
    }
    if buf.capacity() < kind.capacity() || buf.capacity() > 4 * kind.capacity() {
        return;
    }
    with_pool(kind, |p| {
        if p.len() < MAX_POOLED {
            p.push(buf);
        }
    });
}

/// The number of buffers of this kind kept on this thread.
#[cfg(test)]
pub(super) fn pooled(kind: BufferKind) -> usize {
    with_pool(kind, |p| p.len()).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_buffer_is_taken_again() {
        let buf = take(BufferKind::Write);
        assert!(buf.capacity() >= BufferKind::Write.capacity());
        let ptr = buf.as_ptr();
        give(BufferKind::Write, buf, false);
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
        give(BufferKind::Read, buf, true);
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
        give(BufferKind::Read, buf, true);
        assert_eq!(pooled(BufferKind::Read), 0);
        assert_eq!(frame.len(), 2 * 8 * 1024);
    }

    #[test]
    fn buffer_is_kept_once_its_frames_are_gone() {
        let mut buf = take(BufferKind::Read);
        let ptr = buf.as_ptr();
        let capacity = buf.capacity();
        buf.extend_from_slice(b"frame");
        drop(buf.split());
        give(BufferKind::Read, buf, true);
        assert_eq!(pooled(BufferKind::Read), 1);

        // Taken again whole, from the start of its allocation.
        let again = take(BufferKind::Read);
        assert_eq!(again.as_ptr(), ptr);
        assert_eq!(again.capacity(), capacity);
    }

    #[test]
    fn grown_split_buffer_is_not_kept() {
        // A large frame made the buffer grow far beyond its kind's capacity.
        // Once the frame is gone, the space left past it looks like a buffer
        // of normal size, but the allocation is much larger.
        let mut buf = BytesMut::with_capacity(64 * BufferKind::Read.capacity());
        let len = buf.capacity() - 2 * BufferKind::Read.capacity();
        buf.extend_from_slice(&vec![7; len]);
        drop(buf.split());
        assert!(buf.capacity() <= 4 * BufferKind::Read.capacity());
        give(BufferKind::Read, buf, true);
        assert_eq!(pooled(BufferKind::Read), 0);
    }

    #[test]
    fn grown_buffer_is_not_kept() {
        let mut buf = take(BufferKind::Read);
        buf.reserve(8 * BufferKind::Read.capacity());
        give(BufferKind::Read, buf, false);
        assert_eq!(pooled(BufferKind::Read), 0);
    }

    #[test]
    fn pool_is_bounded() {
        let bufs: Vec<_> = (0..MAX_POOLED + 5)
            .map(|_| BytesMut::with_capacity(BufferKind::Write.capacity()))
            .collect();
        for buf in bufs {
            give(BufferKind::Write, buf, false);
        }
        assert_eq!(pooled(BufferKind::Write), MAX_POOLED);
    }
}
