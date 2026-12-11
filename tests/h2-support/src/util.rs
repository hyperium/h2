use bytes::{BufMut, Bytes};
use futures::ready;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};

pub trait RecvBody {
    fn poll_data(&mut self, cx: &mut Context<'_>) -> Poll<Option<Result<Bytes, h2::Error>>>;
}

impl RecvBody for h2::RecvStream<h2::client::Peer> {
    fn poll_data(&mut self, cx: &mut Context<'_>) -> Poll<Option<Result<Bytes, h2::Error>>> {
        h2::RecvStream::<h2::client::Peer>::poll_data(self, cx)
    }
}

impl RecvBody for h2::RecvStream<h2::server::Peer> {
    fn poll_data(&mut self, cx: &mut Context<'_>) -> Poll<Option<Result<Bytes, h2::Error>>> {
        h2::RecvStream::<h2::server::Peer>::poll_data(self, cx)
    }
}

pub fn byte_str(s: &str) -> h2::frame::BytesStr {
    h2::frame::BytesStr::try_from(Bytes::copy_from_slice(s.as_bytes())).unwrap()
}

pub async fn concat(mut body: impl RecvBody) -> Result<Bytes, h2::Error> {
    let mut vec = Vec::new();
    while let Some(chunk) = futures::future::poll_fn(|cx| body.poll_data(cx)).await {
        vec.put(chunk?);
    }
    Ok(vec.into())
}

pub async fn yield_once() {
    let mut yielded = false;
    futures::future::poll_fn(move |cx| {
        if yielded {
            Poll::Ready(())
        } else {
            yielded = true;
            cx.waker().clone().wake();
            Poll::Pending
        }
    })
    .await;
}

/// Should only be called after a non-0 capacity was requested for the stream.
pub trait CapacityStream: Unpin {
    fn poll_capacity(&mut self, cx: &mut Context<'_>) -> Poll<Option<Result<usize, h2::Error>>>;
    fn capacity(&self) -> usize;
}

impl CapacityStream for h2::SendStream<Bytes, h2::client::Peer> {
    fn poll_capacity(&mut self, cx: &mut Context<'_>) -> Poll<Option<Result<usize, h2::Error>>> {
        h2::SendStream::<Bytes, h2::client::Peer>::poll_capacity(self, cx)
    }

    fn capacity(&self) -> usize {
        h2::SendStream::<Bytes, h2::client::Peer>::capacity(self)
    }
}

impl CapacityStream for h2::SendStream<Bytes, h2::server::Peer> {
    fn poll_capacity(&mut self, cx: &mut Context<'_>) -> Poll<Option<Result<usize, h2::Error>>> {
        h2::SendStream::<Bytes, h2::server::Peer>::poll_capacity(self, cx)
    }

    fn capacity(&self) -> usize {
        h2::SendStream::<Bytes, h2::server::Peer>::capacity(self)
    }
}

pub fn wait_for_capacity<S: CapacityStream>(stream: S, target: usize) -> WaitForCapacity<S> {
    WaitForCapacity {
        stream: Some(stream),
        target,
    }
}

pub struct WaitForCapacity<S> {
    stream: Option<S>,
    target: usize,
}

impl<S> WaitForCapacity<S> {
    fn stream(&mut self) -> &mut S {
        self.stream.as_mut().unwrap()
    }
}

impl<S: CapacityStream> Future for WaitForCapacity<S> {
    type Output = S;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        loop {
            let _ = ready!(self.stream().poll_capacity(cx)).unwrap();

            let act = self.stream().capacity();

            // If a non-0 capacity was requested for the stream before calling
            // wait_for_capacity, then poll_capacity should return Pending
            // until there is a non-0 capacity.
            assert_ne!(act, 0);

            if act >= self.target {
                return Poll::Ready(self.stream.take().unwrap());
            }
        }
    }
}
