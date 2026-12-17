// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! End-to-end tests for `arty_uring` covering ALL 4 `io_uring` modes + `ASYNC_CANCEL`:
//! 1. `READV` / `WRITEV` (unregistered `BytesBuf<Global>`)
//! 2. `READ_FIXED` / `WRITE_FIXED` (`PinnedSlabPool` via `SlabRegistry`)
//! 3. `PBUF_RING` (kernel-owned `RawBlockHeader` zero-alloc receive + auto re-provision)
//! 4. `SEND_ZC` (`SameBatch` AND `SeparateBatch` proving `MemoryGuard` stays alive until `F_NOTIF`)
//! 5. `ASYNC_CANCEL` (`MemoryGuard` pinned until terminal `-ECANCELED` CQE)

#![allow(clippy::unwrap_used, reason = "integration tests")]

use std::fs::OpenOptions;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use arty::runtime::Runtime;
use arty_uring::{SendZcOrder, UringContext, UringFile, UringOptions, UringTcpListener, UringTcpStream, UringUdpSocket};
use bytesbuf::{BytesBuf, BytesView};
use bytesbuf_io::{DynStream, Read as _, Write as _};

fn localhost_any() -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)
}

#[derive(Debug)]
struct DropTracker {
    data: Vec<u8>,
    drops: Arc<AtomicUsize>,
}

impl AsRef<[u8]> for DropTracker {
    fn as_ref(&self) -> &[u8] {
        &self.data
    }
}

impl Drop for DropTracker {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Ordering::SeqCst);
    }
}

#[test]
fn uring_all_four_modes_same_batch_and_dyn_stream() {
    let runtime = Runtime::builder().build().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let file_path = dir.path().join("uring_file.bin");

    runtime
        .scheduler()
        .block_on(|cx| async move {
            let uring = UringContext::from_task_with_options(
                &cx,
                UringOptions {
                    send_zc_order: SendZcOrder::SameBatch,
                    ..UringOptions::default()
                },
            )
            .unwrap();
            let slab = uring.slab_pool().unwrap();

            let listener = UringTcpListener::bind_with_context(&cx, uring.clone(), localhost_any()).unwrap();
            let addr = listener.local_addr().unwrap();

            let server = cx.scheduler().spawn(move |_| async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                // 1) Receive via PBUF_RING (mode 3)
                let v1 = stream.recv_pbuf_ring().await.unwrap();
                // 2) Echo via SEND_ZC (mode 4, SameBatch)
                stream.send_zc(v1).await.unwrap();
                // 3) Receive second message via READV (mode 1) and echo via WRITEV
                let b2 = stream.read_any().await.unwrap();
                stream.write(b2.into_view()).await.unwrap();
            });

            let client = UringTcpStream::connect_with_context(&cx, uring.clone(), addr).await.unwrap();
            let mut dyn_client = DynStream::new(client);

            // Send registered slab buffer -> hits WRITE_FIXED (mode 2)!
            let mut fixed_buf = BytesBuf::with_capacity_in(64, slab.clone());
            fixed_buf.put_slice(b"uring-fixed-and-zc");
            dyn_client.write(fixed_buf.into_view()).await.unwrap();

            // Read echo into fixed-slab buffer -> hits READ_FIXED (mode 2)!
            let (_, echo1) = dyn_client
                .read_more_into(BytesBuf::with_capacity_in(64, slab.clone()))
                .await
                .unwrap();
            assert_eq!(echo1.into_view().to_vec(), b"uring-fixed-and-zc");

            // Send unregistered Global buffer -> hits WRITEV (mode 1)
            dyn_client.write(BytesView::copied_from_slice(b"uring-vectored")).await.unwrap();
            let echo2 = dyn_client.read_any().await.unwrap();
            assert_eq!(echo2.into_view().to_vec(), b"uring-vectored");

            server.await.unwrap();

            // UDP PBUF_RING + FIXED send
            let u1 = UringUdpSocket::bind(&cx, localhost_any()).unwrap();
            let u2 = UringUdpSocket::bind(&cx, localhost_any()).unwrap();
            let mut ubuf = BytesBuf::with_capacity_in(64, slab.clone());
            ubuf.put_slice(b"uring-udp");
            u1.send_to(ubuf.into_view(), u2.local_addr().unwrap()).await.unwrap();
            let (uview, _) = u2.recv_from_pbuf_ring().await.unwrap();
            assert_eq!(uview.to_vec(), b"uring-udp");

            // File READ_FIXED / WRITE_FIXED
            let mut opts = OpenOptions::new();
            opts.create(true).truncate(true).read(true).write(true);
            let file = UringFile::open_with_context(&cx, uring.clone(), &file_path, &opts).unwrap();
            let mut fbuf = BytesBuf::with_capacity_in(64, slab.clone());
            fbuf.put_slice(b"uring-file-fixed");
            file.write_at(0, fbuf.into_view()).await.unwrap();
            let (n, rbuf) = file.read_at(0, 16, BytesBuf::with_capacity_in(64, slab)).await.unwrap();
            assert_eq!(n, 16);
            assert_eq!(rbuf.into_view().to_vec(), b"uring-file-fixed");

            let stats = uring.stats().unwrap();
            assert!(stats.vectored_ops >= 2, "expected READV/WRITEV ops, got {stats:?}");
            assert!(stats.fixed_ops >= 4, "expected READ_FIXED/WRITE_FIXED ops, got {stats:?}");
            assert!(stats.pbuf_ring_recvs >= 2, "expected PBUF_RING recvs, got {stats:?}");
            assert_eq!(stats.send_zc_stage1, 1);
            assert_eq!(stats.send_zc_notifs, 1);
            assert_eq!(stats.send_zc_pinned_inflight, 0);
        })
        .unwrap();
}

#[test]
fn uring_send_zc_separate_batch_pins_memory_guard_until_notif_and_async_cancel() {
    let runtime = Runtime::builder().build().unwrap();
    runtime
        .scheduler()
        .block_on(|cx| async move {
            let uring = UringContext::from_task_with_options(
                &cx,
                UringOptions {
                    send_zc_order: SendZcOrder::SeparateBatch,
                    ..UringOptions::default()
                },
            )
            .unwrap();

            let listener = UringTcpListener::bind_with_context(&cx, uring.clone(), localhost_any()).unwrap();
            let addr = listener.local_addr().unwrap();

            let server = cx.scheduler().spawn(move |_| async move {
                let (stream, _) = listener.accept().await.unwrap();
                let v = stream.recv_pbuf_ring().await.unwrap();
                assert_eq!(v.to_vec(), b"pinned-until-notif");
            });

            let client = UringTcpStream::connect_with_context(&cx, uring.clone(), addr).await.unwrap();

            let drops = Arc::new(AtomicUsize::new(0));
            let tracked = BytesView::from_owner(DropTracker {
                data: b"pinned-until-notif".to_vec(),
                drops: Arc::clone(&drops),
            });

            // Stage-1 (`F_MORE`) completes, transferring ownership of `tracked` and dropping caller's handle.
            let sent = client.send_zc(tracked).await.unwrap();
            assert_eq!(sent, 18);

            // Under `SeparateBatch`, `F_NOTIF` has NOT arrived yet — `MemoryGuard` MUST keep payload alive!
            assert_eq!(drops.load(Ordering::SeqCst), 0, "payload freed prematurely before F_NOTIF!");
            assert_eq!(uring.stats().unwrap().send_zc_pinned_inflight, 1);

            // Now deliver Stage-2 (`IORING_CQE_F_NOTIF`) -> `MemoryGuard` drops and frees payload!
            let flushed = uring.flush_deferred_notifs().unwrap();
            assert_eq!(flushed, 1);
            assert_eq!(drops.load(Ordering::SeqCst), 1, "payload must drop once F_NOTIF arrives");
            assert_eq!(uring.stats().unwrap().send_zc_pinned_inflight, 0);

            server.await.unwrap();

            // Verify `ASYNC_CANCEL` retains `MemoryGuard` while pending and drops cleanly on terminal CQE.
            let cancel_drops = Arc::new(AtomicUsize::new(0));
            let cancel_view = BytesView::from_owner(DropTracker {
                data: b"cancel-me".to_vec(),
                drops: Arc::clone(&cancel_drops),
            });
            let guard = cancel_view.extend_lifetime();
            drop(cancel_view);
            {
                let probe = uring.submit_cancellable_probe(guard).unwrap();
                assert_eq!(cancel_drops.load(Ordering::SeqCst), 0, "guard must pin payload while pending");
                drop(probe);
            }
            assert_eq!(cancel_drops.load(Ordering::SeqCst), 1, "guard must drop on ASYNC_CANCEL terminal CQE");
            assert_eq!(uring.stats().unwrap().async_cancels, 1);
        })
        .unwrap();
}
