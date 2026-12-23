use super::{companion_socket, handle_request, metadata_repair};
use std::fs::File;
use std::os::android::net::SocketAddrExt;
use std::os::fd::AsRawFd;
use std::os::unix::net::{SocketAddr, UnixDatagram};
use std::thread;

fn address(label: &str) -> SocketAddr {
    let name = format!("srx.owner.test.{}.{label}", std::process::id());
    SocketAddr::from_abstract_name(name).unwrap()
}

fn bind(addr: &SocketAddr) -> UnixDatagram {
    let socket = UnixDatagram::bind_addr(addr).unwrap();
    assert!(companion_socket::configure(socket.as_raw_fd(), 2));
    socket
}

fn request(addr: &SocketAddr, uid: i32) -> bool {
    let file = File::open("/dev/null").unwrap();
    metadata_repair::request_at(addr, file.as_raw_fd(), uid)
}

#[test]
fn failed_probe_never_transfers_the_file() {
    let addr = address("probe");
    assert!(!request(&addr, 10123));
    let server = bind(&addr);
    let client = thread::spawn(move || request(&addr, 10123));
    let mut payload = [0; 4];
    let (size, _, file) = companion_socket::receive(server.as_raw_fd(), &mut payload).unwrap();
    assert_eq!(&payload[..size], b"F");
    assert!(file.is_none());
    // 丢弃探测包，客户端应在超时后结束，队列中不应有第二个报文。
    assert!(!client.join().unwrap());
    server.set_nonblocking(true).unwrap();
    assert_eq!(
        server.recv(&mut payload).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn invalid_target_is_rejected_after_daemon_restart() {
    let addr = address("restart");
    for _ in 0..2 {
        let server = bind(&addr);
        thread::scope(|scope| {
            let client = scope.spawn(|| request(&addr, 10123));
            handle_request(&server).unwrap();
            if std::os::unix::process::effective_uid() == 0 {
                handle_request(&server).unwrap();
            }
            assert!(!client.join().unwrap());
        });
    }
}

#[test]
fn concurrent_requests_require_root_and_match_their_own_reply() {
    let addr = address("parallel");
    let server = bind(&addr);
    let root = std::os::unix::process::effective_uid() == 0;
    thread::scope(|scope| {
        let first = scope.spawn(|| request(&addr, 10123));
        let second = scope.spawn(|| request(&addr, 10456));
        let mut probes = 0;
        let expected_messages = if root { 4 } else { 2 };
        for _ in 0..expected_messages {
            let mut data = [0; 4];
            let (size, peer) = server.recv_from(&mut data).unwrap();
            let reply = match &data[..size] {
                b"F" => {
                    probes += 1;
                    b'F'
                }
                uid => u8::from(uid == 10123_i32.to_ne_bytes()),
            };
            server.send_to_addr(&[reply], &peer).unwrap();
        }
        assert_eq!(probes, 2);
        assert_eq!(first.join().unwrap(), root);
        assert!(!second.join().unwrap());
        server.set_nonblocking(true).unwrap();
        assert_eq!(
            server.recv(&mut [0; 4]).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    });
}
