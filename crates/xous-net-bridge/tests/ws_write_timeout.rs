use std::io::Write;
use std::net::{TcpListener, TcpStream};
use std::os::fd::AsRawFd;
use std::thread;
use std::time::{Duration, Instant};

fn spawn_silent_listener() -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind localhost");
    let addr = listener.local_addr().expect("local_addr");
    set_recv_buf(listener.as_raw_fd(), 4 * 1024);
    thread::spawn(move || match listener.accept() {
        Ok((sock, _)) => {
            set_recv_buf(sock.as_raw_fd(), 4 * 1024);
            thread::sleep(Duration::from_secs(180));
            drop(sock);
        }
        Err(e) => panic!("listener accept failed: {e:?}"),
    });
    addr
}

fn set_recv_buf(fd: std::os::fd::RawFd, bytes: i32) {
    const SOL_SOCKET: i32 = 1;
    const SO_RCVBUF: i32 = 8;
    let val: i32 = bytes;
    unsafe {
        unsafe extern "C" {
            fn setsockopt(
                fd: i32,
                level: i32,
                optname: i32,
                optval: *const core::ffi::c_void,
                optlen: u32,
            ) -> i32;
        }
        let rc = setsockopt(
            fd,
            SOL_SOCKET,
            SO_RCVBUF,
            &val as *const i32 as *const _,
            std::mem::size_of::<i32>() as u32,
        );
        if rc != 0 {
            eprintln!("set_recv_buf({}) failed: {:?}", bytes, std::io::Error::last_os_error());
        }
    }
}

fn set_send_buf(fd: std::os::fd::RawFd, bytes: i32) {
    const SOL_SOCKET: i32 = 1;
    const SO_SNDBUF: i32 = 7;
    let val: i32 = bytes;
    unsafe {
        unsafe extern "C" {
            fn setsockopt(
                fd: i32,
                level: i32,
                optname: i32,
                optval: *const core::ffi::c_void,
                optlen: u32,
            ) -> i32;
        }
        let rc = setsockopt(
            fd,
            SOL_SOCKET,
            SO_SNDBUF,
            &val as *const i32 as *const _,
            std::mem::size_of::<i32>() as u32,
        );
        if rc != 0 {
            eprintln!("set_send_buf({}) failed: {:?}", bytes, std::io::Error::last_os_error());
        }
    }
}

#[test]
fn set_write_timeout_roundtrips() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    let _accept_thread = thread::spawn(move || {
        let _ = listener.accept();
        thread::sleep(Duration::from_secs(5));
    });
    let stream = TcpStream::connect(addr).expect("connect");
    assert_eq!(stream.write_timeout().expect("read"), None);
    let want = Duration::from_secs(30);
    stream.set_write_timeout(Some(want)).expect("set_write_timeout supported on hosted std");
    let got = stream.write_timeout().expect("read back");
    assert_eq!(got, Some(want), "write_timeout round-trip mismatch");
    stream.set_write_timeout(None).expect("clear");
    assert_eq!(stream.write_timeout().expect("read"), None);
}

#[test]
fn write_to_non_reading_peer_does_not_block_forever() {
    let addr = spawn_silent_listener();
    let stream = TcpStream::connect(addr).expect("connect to silent listener");
    set_send_buf(stream.as_raw_fd(), 4 * 1024);
    stream.set_write_timeout(Some(Duration::from_secs(2))).expect("set_write_timeout");

    let payload = vec![0xa5u8; 16 * 1024 * 1024];
    let start = Instant::now();
    let result = (&stream).write_all(&payload);
    let elapsed = start.elapsed();
    let err = result.expect_err("write_all to non-reading peer should fail, not Ok");
    let kind = err.kind();
    eprintln!("write_to_non_reading_peer: terminated after {:?} with kind={:?} err={:?}", elapsed, kind, err);
    assert!(
        elapsed < Duration::from_secs(120),
        "write_all did not terminate within 120 s (elapsed {:?}); set_write_timeout regressed",
        elapsed
    );
    assert!(
        matches!(
            kind,
            std::io::ErrorKind::TimedOut
                | std::io::ErrorKind::WouldBlock
                | std::io::ErrorKind::BrokenPipe
                | std::io::ErrorKind::ConnectionReset
        ),
        "unexpected error kind {:?} (err={:?}); expected TimedOut/WouldBlock/BrokenPipe/ConnectionReset",
        kind,
        err
    );
}
