//! Counts the server's allocations per request, for requests with a body.
//!
//! Allocation counts vary much less from run to run than times do (they
//! depend a little on how the data arrives in reads), so changes in how the
//! server uses memory per request show here even when they do not show in
//! `main`'s times.
//!
//! The server and the client run on their own threads, each in a
//! current-thread runtime. Only allocations made on the server thread are
//! counted, from the HTTP/2 handshake until the connection closes.

use bytes::Bytes;
use h2::{client, server};
use http::{Request, Response};

use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
    error::Error,
    sync::{mpsc, Arc},
};

use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;

const REQUESTS: usize = 10_000;
/// Requests in flight at a time, and the size of each request's body.
const CASES: [(usize, usize); 8] = [
    (1, 100),
    (1, 4096),
    (1, 16384),
    (1, 65536),
    (100, 100),
    (100, 4096),
    (100, 16384),
    (100, 65536),
];

struct Counting;

thread_local! {
    static COUNTING: Cell<bool> = const { Cell::new(false) };
    static ALLOCATIONS: Cell<u64> = const { Cell::new(0) };
    static BYTES: Cell<u64> = const { Cell::new(0) };
}

fn count(size: usize) {
    let _ = COUNTING.try_with(|counting| {
        if counting.get() {
            ALLOCATIONS.with(|a| a.set(a.get() + 1));
            BYTES.with(|b| b.set(b.get() + size as u64));
        }
    });
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count(layout.size());
        System.alloc(layout)
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        System.dealloc(ptr, layout)
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        count(new_size);
        System.realloc(ptr, layout, new_size)
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

/// Serves one connection, reading each request's body before it responds.
/// Returns the allocations and bytes allocated on this thread meanwhile.
async fn serve_one(listener: &TcpListener) -> Result<(u64, u64), Box<dyn Error>> {
    let (socket, _) = listener.accept().await?;
    ALLOCATIONS.with(|a| a.set(0));
    BYTES.with(|b| b.set(0));
    COUNTING.with(|c| c.set(true));

    let mut connection = server::handshake(socket).await?;
    while let Some(result) = connection.accept().await {
        let Ok((request, mut respond)) = result else {
            break;
        };
        tokio::task::spawn_local(async move {
            let mut body = request.into_body();
            while let Some(data) = body.data().await {
                let data = data.unwrap();
                let _ = body.flow_control().release_capacity(data.len());
            }
            let mut send = respond.send_response(Response::new(()), false).unwrap();
            send.send_data(Bytes::from_static(b"pong"), true).unwrap();
        });
    }

    COUNTING.with(|c| c.set(false));
    Ok((ALLOCATIONS.with(|a| a.get()), BYTES.with(|b| b.get())))
}

async fn send_requests(
    addr: std::net::SocketAddr,
    in_flight: usize,
    body_len: usize,
) -> Result<(), Box<dyn Error>> {
    let tcp = TcpStream::connect(addr).await?;
    let (client, h2) = client::handshake(tcp).await?;
    let connection = tokio::spawn(async move {
        let _ = h2.await;
    });

    let body = Bytes::from(vec![0; body_len]);
    let in_flight_permits = Arc::new(Semaphore::new(in_flight));
    let mut handles = Vec::with_capacity(REQUESTS);
    for _ in 0..REQUESTS {
        let permit = in_flight_permits.clone().acquire_owned().await?;
        let mut client = client.clone().ready().await?;
        let request = Request::builder().method("POST").body(()).unwrap();
        let (response, mut send) = client.send_request(request, false)?;
        send.send_data(body.clone(), true)?;
        handles.push(tokio::spawn(async move {
            let response = response.await.unwrap();
            let mut body = response.into_body();
            while let Some(chunk) = body.data().await {
                let _ = body.flow_control().release_capacity(chunk.unwrap().len());
            }
            drop(permit);
        }));
    }
    for handle in handles {
        handle.await?;
    }

    // Close the connection, so that the server stops counting.
    drop(client);
    connection.abort();
    let _ = connection.await;
    Ok(())
}

fn main() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();

    let (counts_tx, counts_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let local = tokio::task::LocalSet::new();
        local.block_on(&rt, async move {
            let listener = TcpListener::from_std(listener).unwrap();
            for _ in CASES {
                let counts = serve_one(&listener).await.unwrap();
                counts_tx.send(counts).unwrap();
            }
        });
    });

    println!("H2 server allocations per request, requests with a body ({REQUESTS} per case):");
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    for (in_flight, body_len) in CASES {
        rt.block_on(send_requests(addr, in_flight, body_len))
            .unwrap();
        let (allocations, bytes) = counts_rx.recv().unwrap();
        println!(
            "{in_flight} in flight, {body_len} B body: {:.2} allocations, {:.0} bytes",
            allocations as f64 / REQUESTS as f64,
            bytes as f64 / REQUESTS as f64
        );
    }
}
