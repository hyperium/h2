mod buffer_pool;
mod error;
mod framed_read;
mod framed_write;

pub use self::error::{SendError, UserError};

use self::framed_read::FramedRead;
use self::framed_write::FramedWrite;

use crate::frame::{self, Data, Frame};
use crate::proto::Error;

use bytes::Buf;
use futures_core::Stream;
use futures_sink::Sink;
use std::pin::Pin;
use std::task::{Context, Poll};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_util::codec::length_delimited;
use tokio_util::codec::FramedRead as InnerFramedRead;

use std::io;

#[derive(Debug)]
pub struct Codec<T, B> {
    inner: FramedRead<FramedWrite<T, B>>,
}

impl<T, B> Codec<T, B>
where
    T: AsyncRead + AsyncWrite + Unpin,
    B: Buf,
{
    /// Returns a new `Codec` with the default max frame size
    #[inline]
    pub fn new(io: T) -> Self {
        Self::with_max_recv_frame_size(io, frame::DEFAULT_MAX_FRAME_SIZE as usize)
    }

    /// Returns a new `Codec` with the given maximum frame size
    pub fn with_max_recv_frame_size(io: T, max_frame_size: usize) -> Self {
        // Wrap with writer
        let framed_write = FramedWrite::new(io);

        // Delimit the frames
        let delimited = length_delimited::Builder::new()
            .big_endian()
            .length_field_length(3)
            .length_adjustment(9)
            .num_skip(0) // Don't skip the header
            .new_codec();
        // No read buffer until there is data to read, see `FramedRead::new`.
        let delimited = InnerFramedRead::with_capacity(framed_write, delimited, 0);

        let mut inner = FramedRead::new(delimited);

        // Use FramedRead's method since it checks the value is within range.
        inner.set_max_frame_size(max_frame_size);

        Codec { inner }
    }
}

impl<T, B> Codec<T, B> {
    /// Updates the max received frame size.
    ///
    /// The change takes effect the next time a frame is decoded. In other
    /// words, if a frame is currently in process of being decoded with a frame
    /// size greater than `val` but less than the max frame size in effect
    /// before calling this function, then the frame will be allowed.
    #[inline]
    pub fn set_max_recv_frame_size(&mut self, val: usize) {
        self.inner.set_max_frame_size(val)
    }

    /// Returns the current max received frame size setting.
    ///
    /// This is the largest size this codec will accept from the wire. Larger
    /// frames will be rejected.
    #[cfg(feature = "unstable")]
    #[inline]
    pub fn max_recv_frame_size(&self) -> usize {
        self.inner.max_frame_size()
    }

    /// Returns the max frame size that can be sent to the peer.
    pub fn max_send_frame_size(&self) -> usize {
        self.inner.get_ref().max_frame_size()
    }

    /// Set the peer's max frame size.
    pub fn set_max_send_frame_size(&mut self, val: usize) {
        self.framed_write().set_max_frame_size(val)
    }

    /// Set the peer's header table size size.
    pub fn set_send_header_table_size(&mut self, val: usize) {
        self.framed_write().set_header_table_size(val)
    }

    /// Set the decoder header table size size.
    pub fn set_recv_header_table_size(&mut self, val: usize) {
        self.inner.set_header_table_size(val)
    }

    /// Set the max header list size that can be received.
    pub fn set_max_recv_header_list_size(&mut self, val: usize) {
        self.inner.set_max_header_list_size(val);
    }

    /// Get a reference to the inner stream.
    #[cfg(feature = "unstable")]
    pub fn get_ref(&self) -> &T {
        self.inner.get_ref().get_ref()
    }

    /// Get a mutable reference to the inner stream.
    pub fn get_mut(&mut self) -> &mut T {
        self.inner.get_mut().get_mut()
    }

    /// Takes the data payload value that was fully written to the socket
    pub(crate) fn take_last_data_frame(&mut self) -> Option<Data<B>> {
        self.framed_write().take_last_data_frame()
    }

    fn framed_write(&mut self) -> &mut FramedWrite<T, B> {
        self.inner.get_mut()
    }
}

impl<T, B> Codec<T, B>
where
    T: AsyncWrite + Unpin,
    B: Buf,
{
    /// Returns `Ready` when the codec can buffer a frame
    pub fn poll_ready(&mut self, cx: &mut Context) -> Poll<io::Result<()>> {
        self.framed_write().poll_ready(cx)
    }

    /// Returns whether the codec can buffer a frame without flushing the
    /// underlying I/O object.
    pub(crate) fn has_send_capacity(&mut self) -> bool {
        self.framed_write().has_capacity()
    }

    /// Buffer a frame.
    ///
    /// `poll_ready` must be called first to ensure that a frame may be
    /// accepted.
    ///
    /// TODO: Rename this to avoid conflicts with Sink::buffer
    pub fn buffer(&mut self, item: Frame<B>) -> Result<(), UserError> {
        self.framed_write().buffer(item)
    }

    /// Flush buffered data to the wire
    pub fn flush(&mut self, cx: &mut Context) -> Poll<io::Result<()>> {
        self.framed_write().flush(cx)
    }

    /// Shutdown the send half
    pub fn shutdown(&mut self, cx: &mut Context) -> Poll<io::Result<()>> {
        self.framed_write().shutdown(cx)
    }
}

impl<T, B> Stream for Codec<T, B>
where
    T: AsyncRead + Unpin,
{
    type Item = Result<Frame, Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Pin::new(&mut self.inner).poll_next(cx)
    }
}

impl<T, B> Sink<Frame<B>> for Codec<T, B>
where
    T: AsyncWrite + Unpin,
    B: Buf,
{
    type Error = SendError;

    fn start_send(mut self: Pin<&mut Self>, item: Frame<B>) -> Result<(), Self::Error> {
        Codec::buffer(&mut self, item)?;
        Ok(())
    }
    /// Returns `Ready` when the codec can buffer a frame
    fn poll_ready(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.framed_write().poll_ready(cx).map_err(Into::into)
    }

    /// Flush buffered data to the wire
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.framed_write().flush(cx).map_err(Into::into)
    }

    fn poll_close(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        ready!(self.shutdown(cx))?;
        Poll::Ready(Ok(()))
    }
}

// TODO: remove (or improve) this
impl<T> From<T> for Codec<T, bytes::Bytes>
where
    T: AsyncRead + AsyncWrite + Unpin,
{
    fn from(src: T) -> Self {
        Self::new(src)
    }
}

#[cfg(test)]
mod tests {
    use super::buffer_pool::{self, BufferKind};
    use super::*;
    use crate::frame::Ping;
    use bytes::Bytes;
    use std::collections::VecDeque;
    use std::task::{RawWaker, RawWakerVTable, Waker};
    use tokio::io::ReadBuf;

    /// Reads the queued chunks, one per read, then is pending. Takes every
    /// write, or only up to `write_budget` bytes and then is pending.
    #[derive(Default)]
    struct Io {
        reads: VecDeque<Vec<u8>>,
        written: Vec<u8>,
        write_budget: Option<usize>,
    }

    impl AsyncRead for Io {
        fn poll_read(
            mut self: Pin<&mut Self>,
            _: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            match self.reads.pop_front() {
                Some(chunk) => {
                    buf.put_slice(&chunk);
                    Poll::Ready(Ok(()))
                }
                None => Poll::Pending,
            }
        }
    }

    impl AsyncWrite for Io {
        fn poll_write(
            mut self: Pin<&mut Self>,
            _: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            let n = match self.write_budget {
                Some(0) => return Poll::Pending,
                Some(budget) => {
                    let n = budget.min(buf.len());
                    self.write_budget = Some(budget - n);
                    n
                }
                None => buf.len(),
            };
            self.written.extend_from_slice(&buf[..n]);
            Poll::Ready(Ok(n))
        }

        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    fn noop_waker() -> Waker {
        fn clone(_: *const ()) -> RawWaker {
            RawWaker::new(std::ptr::null(), &VTABLE)
        }
        fn noop(_: *const ()) {}
        static VTABLE: RawWakerVTable = RawWakerVTable::new(clone, noop, noop, noop);
        // Safety: the vtable functions do nothing with the data pointer.
        unsafe { Waker::from_raw(RawWaker::new(std::ptr::null(), &VTABLE)) }
    }

    fn data_frame(payload: &[u8]) -> Vec<u8> {
        let len = payload.len() as u32;
        let mut frame = vec![
            (len >> 16) as u8,
            (len >> 8) as u8,
            len as u8,
            0x0,
            0,
            0,
            0,
            0,
            1,
        ];
        frame.extend_from_slice(payload);
        frame
    }

    /// The (type, flags, length) of each frame in `bytes`.
    fn frame_heads(mut bytes: &[u8]) -> Vec<(u8, u8, usize)> {
        let mut heads = vec![];
        while !bytes.is_empty() {
            let len = (bytes[0] as usize) << 16 | (bytes[1] as usize) << 8 | bytes[2] as usize;
            heads.push((bytes[3], bytes[4], len));
            bytes = &bytes[frame::HEADER_LEN + len..];
        }
        heads
    }

    fn ping_frame(payload: [u8; 8]) -> Vec<u8> {
        let mut frame = vec![0, 0, 8, 0x6, 0, 0, 0, 0, 0];
        frame.extend_from_slice(&payload);
        frame
    }

    fn next_frame(codec: &mut Codec<Io, Bytes>) -> Poll<Option<Result<Frame, Error>>> {
        let waker = noop_waker();
        let mut cx = Context::from_waker(&waker);
        Pin::new(codec).poll_next(&mut cx)
    }

    fn read_capacity(codec: &Codec<Io, Bytes>) -> usize {
        codec.inner.read_buffer_capacity()
    }

    fn write_capacity(codec: &Codec<Io, Bytes>) -> usize {
        codec.inner.get_ref().write_buffer_capacity()
    }

    #[test]
    fn idle_connection_releases_read_buffer() {
        let mut codec = Codec::<Io, Bytes>::new(Io::default());
        assert_eq!(read_capacity(&codec), 0);

        codec.get_mut().reads.push_back(ping_frame(*b"pingpong"));
        match next_frame(&mut codec) {
            Poll::Ready(Some(Ok(Frame::Ping(ping)))) => assert_eq!(ping.payload(), b"pingpong"),
            other => panic!("unexpected {other:?}"),
        }
        assert!(next_frame(&mut codec).is_pending());
        assert_eq!(read_capacity(&codec), 0);

        // Reading again after the release.
        codec.get_mut().reads.push_back(ping_frame(*b"12345678"));
        match next_frame(&mut codec) {
            Poll::Ready(Some(Ok(Frame::Ping(ping)))) => assert_eq!(ping.payload(), b"12345678"),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn read_buffer_shared_with_a_frame_is_kept() {
        let mut codec = Codec::<Io, Bytes>::new(Io::default());

        // A DATA frame on stream 1: its payload is a slice of the read buffer.
        codec.get_mut().reads.push_back(data_frame(b"hello"));
        let first = match next_frame(&mut codec) {
            Poll::Ready(Some(Ok(Frame::Data(data)))) => data,
            other => panic!("unexpected {other:?}"),
        };

        // Idle while the payload is still held: the rest of the buffer is
        // kept for the next read.
        assert!(next_frame(&mut codec).is_pending());
        assert_eq!(read_capacity(&codec), 0);
        assert_eq!(buffer_pool::pooled(BufferKind::Read), 1);

        // The next frame is read into what is left of it: right after the
        // first one, in the same allocation.
        codec.get_mut().reads.push_back(data_frame(b"world"));
        let second = match next_frame(&mut codec) {
            Poll::Ready(Some(Ok(Frame::Data(data)))) => data,
            other => panic!("unexpected {other:?}"),
        };
        let first_end = first.payload().as_ptr() as usize + first.payload().len();
        assert_eq!(
            second.payload().as_ptr() as usize,
            first_end + frame::HEADER_LEN
        );
        assert_eq!(first.payload(), &b"hello"[..]);
        assert_eq!(second.payload(), &b"world"[..]);
    }

    #[test]
    fn read_buffer_is_kept_once_frames_are_gone() {
        let mut codec = Codec::<Io, Bytes>::new(Io::default());
        codec.get_mut().reads.push_back(ping_frame(*b"pingpong"));
        assert!(matches!(
            next_frame(&mut codec),
            Poll::Ready(Some(Ok(Frame::Ping(_))))
        ));
        assert!(next_frame(&mut codec).is_pending());
        assert_eq!(read_capacity(&codec), 0);

        // The PING was copied out of the buffer, so nothing uses it: it is
        // kept whole, from the start of its allocation.
        let (buf, used) = buffer_pool::take(BufferKind::Read);
        assert_eq!(used, 0);
        assert_eq!(buf.capacity(), BufferKind::Read.capacity());
    }

    #[test]
    fn partial_write_keeps_write_buffer() {
        let waker = noop_waker();
        let mut cx = Context::from_waker(&waker);
        let mut codec = Codec::<Io, Bytes>::new(Io {
            write_budget: Some(5),
            ..Default::default()
        });

        assert!(codec.poll_ready(&mut cx).is_ready());
        codec.buffer(Ping::new(*b"pingpong").into()).unwrap();
        assert!(codec.flush(&mut cx).is_pending());
        // Not all written: the buffer holds the rest.
        assert!(write_capacity(&codec) > 0);
        assert_eq!(buffer_pool::pooled(BufferKind::Write), 0);

        codec.get_mut().write_budget = None;
        assert!(codec.flush(&mut cx).is_ready());
        assert_eq!(write_capacity(&codec), 0);
        assert_eq!(codec.get_mut().written, ping_frame(*b"pingpong"));
    }

    #[test]
    fn chained_data_frame_is_written_whole() {
        // A DATA payload this big is written from the frame itself, after
        // the header in the write buffer.
        let waker = noop_waker();
        let mut cx = Context::from_waker(&waker);
        let mut codec = Codec::<Io, Bytes>::new(Io {
            write_budget: Some(100),
            ..Default::default()
        });
        let payload: Vec<u8> = (0..8192).map(|i| i as u8).collect();

        assert!(codec.poll_ready(&mut cx).is_ready());
        codec
            .buffer(frame::Data::new(1.into(), Bytes::from(payload.clone())).into())
            .unwrap();
        assert!(codec.flush(&mut cx).is_pending());
        assert!(write_capacity(&codec) > 0);

        codec.get_mut().write_budget = None;
        assert!(codec.flush(&mut cx).is_ready());
        assert_eq!(write_capacity(&codec), 0);
        assert_eq!(codec.get_mut().written, data_frame(&payload));
    }

    #[test]
    fn continuation_frames_are_written_before_release() {
        // A header block bigger than the max frame size is sent as HEADERS
        // and CONTINUATION frames, encoded one after another into the write
        // buffer as each is written.
        let waker = noop_waker();
        let mut cx = Context::from_waker(&waker);
        let mut codec = Codec::<Io, Bytes>::new(Io::default());

        let mut fields = http::HeaderMap::new();
        let value = "a".repeat(40 * 1024);
        fields.insert("x-big", http::HeaderValue::from_str(&value).unwrap());
        let pseudo = frame::Pseudo::request(
            http::Method::GET,
            http::Uri::from_static("http://localhost/"),
            None,
        );
        let headers = frame::Headers::new(1.into(), pseudo, fields);

        assert!(codec.poll_ready(&mut cx).is_ready());
        codec.buffer(headers.into()).unwrap();
        assert!(codec.flush(&mut cx).is_ready());
        assert_eq!(write_capacity(&codec), 0);

        let heads = frame_heads(&codec.get_mut().written);
        assert!(heads.len() >= 2, "{heads:?}");
        assert_eq!(heads[0].0, 0x1, "{heads:?}");
        for &(kind, _, len) in &heads[1..] {
            assert_eq!(kind, 0x9, "{heads:?}");
            assert!(len <= frame::DEFAULT_MAX_FRAME_SIZE as usize);
        }
        // END_HEADERS only on the last one.
        assert_eq!(heads.last().unwrap().1 & 0x4, 0x4);
        assert!(heads[..heads.len() - 1].iter().all(|h| h.1 & 0x4 == 0));
    }

    #[test]
    fn partial_frame_keeps_read_buffer() {
        let mut codec = Codec::<Io, Bytes>::new(Io::default());
        let frame = ping_frame(*b"pingpong");

        codec.get_mut().reads.push_back(frame[..5].to_vec());
        assert!(next_frame(&mut codec).is_pending());
        assert!(read_capacity(&codec) > 0);

        codec.get_mut().reads.push_back(frame[5..].to_vec());
        match next_frame(&mut codec) {
            Poll::Ready(Some(Ok(Frame::Ping(ping)))) => assert_eq!(ping.payload(), b"pingpong"),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn flushed_connection_releases_write_buffer() {
        let waker = noop_waker();
        let mut cx = Context::from_waker(&waker);
        let mut codec = Codec::<Io, Bytes>::new(Io::default());
        assert_eq!(write_capacity(&codec), 0);

        for payload in [*b"pingpong", *b"12345678"] {
            assert!(codec.poll_ready(&mut cx).is_ready());
            codec.buffer(Ping::new(payload).into()).unwrap();
            assert!(write_capacity(&codec) > 0);
            // The second frame reuses the buffer the first one gave back.
            assert_eq!(buffer_pool::pooled(BufferKind::Write), 0);
            assert!(codec.flush(&mut cx).is_ready());
            assert_eq!(write_capacity(&codec), 0);
            assert_eq!(buffer_pool::pooled(BufferKind::Write), 1);
        }

        let mut expected = ping_frame(*b"pingpong");
        expected.extend(ping_frame(*b"12345678"));
        assert_eq!(codec.get_mut().written, expected);
    }
}
