//! Buffers of connections that went idle, kept for connections that become
//! busy.
//!
//! A connection holds its read and write buffers only while it has something
//! to read or write. When it goes idle, it gives them back here, and the next
//! connection on the same thread that needs a buffer takes one from here: the
//! buffers in use follow the connections that are busy at the same time, not
//! all connections, without an allocation each time a connection wakes up.

use crate::frame;

use bytes::BytesMut;
use std::cell::RefCell;

/// Buffers kept per thread, for each kind.
const MAX_POOLED: usize = 32;

/// The largest allocation a kept buffer may have. Buffers grow for large
/// frames: two frames of the default max frame size (16 KB) and their headers
/// fit, so a read buffer that grew for them is kept.
const MAX_POOLED_SIZE: usize = 64 * 1024;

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

/// A buffer kept for later, with how much of its allocation lies before it.
///
/// Frames are split off from the front of a read buffer. What is left shares
/// the allocation with them, and may still do so while it is kept here: the
/// frames' memory then stays alive until both are gone. `used` bounds how much
/// of the allocation that can be, so that the whole allocation is known to be
/// small enough to keep.
struct Pooled {
    buf: BytesMut,
    used: usize,
}

thread_local! {
    static READ: RefCell<Vec<Pooled>> = const { RefCell::new(Vec::new()) };
    static WRITE: RefCell<Vec<Pooled>> = const { RefCell::new(Vec::new()) };
}

fn with_pool<R>(kind: BufferKind, f: impl FnOnce(&mut Vec<Pooled>) -> R) -> Option<R> {
    let pool = match kind {
        BufferKind::Read => &READ,
        BufferKind::Write => &WRITE,
    };
    // Not available while the thread is being torn down: then buffers are
    // allocated and freed as usual.
    pool.try_with(|p| f(&mut p.borrow_mut())).ok()
}

/// An empty buffer, and how many bytes of its allocation lie before it.
///
/// A new buffer has `kind.capacity()`. One that frames were split off from
/// before may have less, even none: when it needs more room once those frames
/// are gone, it moves back to the start of its allocation instead of
/// allocating.
pub(super) fn take(kind: BufferKind) -> (BytesMut, usize) {
    match with_pool(kind, |p| p.pop()).flatten() {
        Some(Pooled { buf, used }) => reclaim(buf, used),
        None => (BytesMut::with_capacity(kind.capacity()), 0),
    }
}

/// Moves a buffer back to the start of its allocation if the frames split
/// off from it are gone: then nothing lies before it. While a frame still
/// uses it, this changes nothing and allocates nothing.
fn reclaim(mut buf: BytesMut, used: usize) -> (BytesMut, usize) {
    if used > 0 && buf.is_empty() && buf.try_reclaim(buf.capacity() + 1) {
        return (buf, 0);
    }
    (buf, used)
}

/// Keeps a buffer for later, emptied, or frees it.
///
/// `used` is at least how many bytes of the buffer's allocation lie before it:
/// those of the frames split off from it since it was first taken. The whole
/// allocation is then at most `used` plus its capacity, and buffers whose
/// allocation may be larger than `MAX_POOLED_SIZE` are freed rather than
/// kept.
pub(super) fn give(kind: BufferKind, mut buf: BytesMut, used: usize) {
    buf.clear();
    // The frames are often still in use here, so this is tried again when
    // the buffer is taken.
    let (buf, used) = reclaim(buf, used);
    if used == 0 {
        // A whole buffer.
        if buf.capacity() < kind.capacity() || buf.capacity() > MAX_POOLED_SIZE {
            return;
        }
    } else {
        // What is left of a buffer that frames still use. Room for less than
        // a frame header is not worth a read: the next one would have to
        // allocate anyway. With no room at all, the next read takes the
        // allocation back once the frames are gone, without reading.
        let spare = buf.capacity();
        if (spare > 0 && spare < frame::HEADER_LEN) || used + spare > MAX_POOLED_SIZE {
            return;
        }
    }
    with_pool(kind, |p| {
        if p.len() < MAX_POOLED {
            p.push(Pooled { buf, used });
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
        let (buf, used) = take(BufferKind::Write);
        assert_eq!(used, 0);
        assert!(buf.capacity() >= BufferKind::Write.capacity());
        let ptr = buf.as_ptr();
        give(BufferKind::Write, buf, 0);
        assert_eq!(pooled(BufferKind::Write), 1);

        let (again, used) = take(BufferKind::Write);
        assert_eq!(again.as_ptr(), ptr);
        assert!(again.is_empty());
        assert_eq!(used, 0);
        assert_eq!(pooled(BufferKind::Write), 0);
    }

    #[test]
    fn rest_of_split_buffer_is_kept() {
        let (mut buf, used) = take(BufferKind::Read);
        buf.extend_from_slice(b"frame");
        // A decoded frame still uses the buffer's memory.
        let frame = buf.split();
        let rest = buf.capacity();
        give(BufferKind::Read, buf, used + frame.len());
        assert_eq!(pooled(BufferKind::Read), 1);

        let (again, used) = take(BufferKind::Read);
        assert_eq!(again.capacity(), rest);
        assert_eq!(used, frame.len());
        assert_eq!(&frame[..], b"frame");
    }

    #[test]
    fn buffer_is_whole_again_once_its_frames_are_gone() {
        let (mut buf, used) = take(BufferKind::Read);
        let ptr = buf.as_ptr();
        let capacity = buf.capacity();
        buf.extend_from_slice(b"frame");
        drop(buf.split());
        give(BufferKind::Read, buf, used + 5);

        let (again, used) = take(BufferKind::Read);
        assert_eq!(used, 0);
        assert_eq!(again.as_ptr(), ptr);
        assert_eq!(again.capacity(), capacity);
    }

    #[test]
    fn full_split_buffer_is_kept() {
        // All of the buffer was split off and a frame still uses it: nothing
        // is left to read into, but the allocation is reused once the frame
        // is gone.
        let (mut buf, used) = take(BufferKind::Read);
        let ptr = buf.as_ptr();
        let len = buf.capacity();
        buf.extend_from_slice(&vec![7; len]);
        let frame = buf.split();
        give(BufferKind::Read, buf, used + len);
        assert_eq!(pooled(BufferKind::Read), 1);

        let (mut again, used) = take(BufferKind::Read);
        assert_eq!(used, len);
        drop(frame);
        again.reserve(1);
        assert_eq!(again.as_ptr(), ptr);
    }

    #[test]
    fn rest_smaller_than_a_frame_header_is_not_kept() {
        let (mut buf, used) = take(BufferKind::Read);
        let len = buf.capacity() - (frame::HEADER_LEN - 1);
        buf.extend_from_slice(&vec![7; len]);
        let frame = buf.split();
        give(BufferKind::Read, buf, used + len);
        assert_eq!(pooled(BufferKind::Read), 0);
        drop(frame);
    }

    #[test]
    fn grown_split_buffer_is_not_kept() {
        // A large frame made the buffer grow far beyond its kind's capacity,
        // and still uses it. The space left past it looks like a buffer of
        // normal size, but the allocation is much larger.
        let mut buf = BytesMut::with_capacity(64 * BufferKind::Read.capacity());
        let len = buf.capacity() - 2 * BufferKind::Read.capacity();
        buf.extend_from_slice(&vec![7; len]);
        let frame = buf.split();
        assert!(buf.capacity() <= MAX_POOLED_SIZE);
        give(BufferKind::Read, buf, len);
        assert_eq!(pooled(BufferKind::Read), 0);
        drop(frame);
    }

    #[test]
    fn grown_buffer_is_not_kept_once_its_frames_are_gone() {
        let mut buf = BytesMut::with_capacity(64 * BufferKind::Read.capacity());
        let len = buf.capacity() - 2 * BufferKind::Read.capacity();
        buf.extend_from_slice(&vec![7; len]);
        drop(buf.split());
        give(BufferKind::Read, buf, len);
        assert_eq!(pooled(BufferKind::Read), 0);
    }

    #[test]
    fn grown_buffer_is_not_kept() {
        let (mut buf, used) = take(BufferKind::Read);
        buf.reserve(2 * MAX_POOLED_SIZE);
        give(BufferKind::Read, buf, used);
        assert_eq!(pooled(BufferKind::Read), 0);
    }

    #[test]
    fn pool_is_bounded() {
        let bufs: Vec<_> = (0..MAX_POOLED + 5)
            .map(|_| BytesMut::with_capacity(BufferKind::Write.capacity()))
            .collect();
        for buf in bufs {
            give(BufferKind::Write, buf, 0);
        }
        assert_eq!(pooled(BufferKind::Write), MAX_POOLED);
    }
}
