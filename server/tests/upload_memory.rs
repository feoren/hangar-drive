//! A measurement, not a check (run with `--ignored --nocapture`): the heap the server holds for
//! uploads in flight, each stopped just before its last bytes. Its own test binary, because the
//! counting allocator counts the whole process; the client sends from one buffer made before the
//! measurement, so it adds next to nothing.
//!
//! One account has at most `HANGAR_DRIVE_UPLOADS_PER_ACCOUNT` of them at once, so the figure for
//! large objects times that number must stay well below the container's `mem_limit`
//! (`docker-compose.yml`).

mod common;

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use common::*;
use hangar_drive_protocol::api::object_path;
use hangar_drive_protocol::ids::ObjectId;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

struct Counting;

static CURRENT: AtomicUsize = AtomicUsize::new(0);

// SAFETY: every call forwards to the system allocator with the caller's layout and pointer
// unchanged, so the allocator contract is the system allocator's; the counter only observes.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: forwarded as is (see the impl).
        let p = unsafe { System.alloc(layout) };
        if !p.is_null() {
            CURRENT.fetch_add(layout.size(), Ordering::Relaxed);
        }
        p
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: forwarded as is (see the impl).
        let p = unsafe { System.alloc_zeroed(layout) };
        if !p.is_null() {
            CURRENT.fetch_add(layout.size(), Ordering::Relaxed);
        }
        p
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: forwarded as is (see the impl).
        unsafe { System.dealloc(ptr, layout) };
        CURRENT.fetch_sub(layout.size(), Ordering::Relaxed);
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: forwarded as is (see the impl).
        let p = unsafe { System.realloc(ptr, layout, new_size) };
        if !p.is_null() {
            CURRENT.fetch_add(new_size, Ordering::Relaxed);
            CURRENT.fetch_sub(layout.size(), Ordering::Relaxed);
        }
        p
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

const MIB: f64 = 1024.0 * 1024.0;
/// The server's default of uploads per account.
const UPLOADS: usize = 32;
/// Bytes of each body held back, so its upload stays in flight.
const HELD_BACK: usize = 1024;

#[tokio::test]
#[ignore]
async fn measure_the_heap_held_by_uploads_in_flight() {
    let mut server = TestServer::with("upload-memory", Options::default()).await;
    let a = Device::new();
    let account = Account::create(&server, &a, &[]).await;
    let token = account.sign_in(&server, &a).await.token.clone().unwrap();
    let folder = Folder::new();
    for size in [4 << 20, 250 << 10] {
        let body = vec![7u8; size];
        let baseline = CURRENT.load(Ordering::Relaxed);
        let mut open = Vec::with_capacity(UPLOADS);
        for _ in 0..UPLOADS {
            let path = object_path(&folder.id, &ObjectId::from_bytes(random()));
            let mut stream = TcpStream::connect(server.addr).await.unwrap();
            let head = format!(
                "PUT {path} HTTP/1.1\r\nHost: localhost\r\nContent-Length: {size}\r\n\
                 Authorization: Bearer {token}\r\nExpect: 100-continue\r\n\r\n"
            );
            stream.write_all(head.as_bytes()).await.unwrap();
            let mut answer = [0u8; 256];
            let n = stream.read(&mut answer).await.unwrap();
            assert!(
                answer[..n].starts_with(b"HTTP/1.1 100"),
                "{}",
                String::from_utf8_lossy(&answer[..n])
            );
            stream.write_all(&body[..size - HELD_BACK]).await.unwrap();
            open.push(stream);
        }
        // What was sent has been read and written by then.
        tokio::time::sleep(Duration::from_secs(2)).await;
        let held = CURRENT.load(Ordering::Relaxed).saturating_sub(baseline);
        eprintln!(
            "{UPLOADS} uploads of {} KiB in flight: {:.1} MiB held, {:.2} MiB each",
            size >> 10,
            held as f64 / MIB,
            held as f64 / MIB / UPLOADS as f64,
        );
        drop(open);
        // The server notices the closed connections and frees their slots.
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    server.stop().await.unwrap();
}
