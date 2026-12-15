//! Compatibility transport for HyOS runtimes whose companion socket is inaccessible
//! after specialization. The spawner obtains the broker while still privileged;
//! each child supplies a fresh socket and the companion verifies its kernel credentials.

use crate::platform::{companion_socket, fs, proc_identity};
use std::ffi::c_void;
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd, RawFd};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

const BOOTSTRAP_TIMEOUT: i64 = 3;
const MAX_IN_FLIGHT: usize = 128;
static IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);

fn socket_pair(kind: i32) -> Option<(OwnedFd, OwnedFd)> {
    let mut fds = [-1; 2];
    // SAFETY: fds has room for both descriptors and socketpair initializes them on success.
    if unsafe {
        libc::socketpair(
            libc::AF_UNIX,
            kind | libc::SOCK_CLOEXEC,
            0,
            fds.as_mut_ptr(),
        )
    } != 0
    {
        return None;
    }
    // SAFETY: socketpair returned two distinct owned descriptors.
    Some(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
}

/// Called in the privileged spawner, before its children change SELinux domains.
pub(super) fn prepare(
    connect: unsafe extern "C" fn(*mut c_void) -> i32,
    handle: *mut c_void,
) -> Option<OwnedFd> {
    let (client, server) = socket_pair(libc::SOCK_DGRAM)?;
    if !companion_socket::configure(server.as_raw_fd(), 0) {
        return None;
    }
    // SAFETY: the handle and function were supplied by the runtime for this module.
    let fd = unsafe { connect(handle) };
    if fd < 0 {
        return None;
    }
    // SAFETY: a successful connectCompanion transfers ownership to the caller.
    let control = unsafe { OwnedFd::from_raw_fd(fd) };
    let fd = control.as_raw_fd();
    let mut reply = [0; 4];
    if !companion_socket::configure(fd, BOOTSTRAP_TIMEOUT)
        || !companion_socket::send(fd, b"B", None)
        || !companion_socket::send(fd, b"B", Some(server.as_raw_fd()))
        || !fs::read_all_timeout(
            fd,
            &mut reply,
            Duration::from_secs(BOOTSTRAP_TIMEOUT as u64),
        )
        || i32::from_ne_bytes(reply) != 1
    {
        return None;
    }
    Some(client)
}

/// Post-fork: no allocation or locks; transfer one endpoint to the privileged broker.
pub(super) fn connect(broker: RawFd) -> Option<RawFd> {
    if broker < 0 {
        return None;
    }
    let (client, server) = socket_pair(libc::SOCK_STREAM)?;
    // Enable credentials before a client can queue its first message.
    if !companion_socket::configure(server.as_raw_fd(), 10)
        || !companion_socket::try_send(broker, b"H", Some(server.as_raw_fd()))
    {
        return None;
    }
    Some(client.into_raw_fd())
}

/// The control request is accepted only from root and the same process must send the FD.
pub(crate) fn accept_bootstrap(control: RawFd, caller: &libc::ucred) -> bool {
    if caller.uid != 0 {
        return false;
    }
    let Some(start_time) = proc_identity::process_start_time_ticks(caller.pid) else {
        return false;
    };
    let mut marker = [0u8; 1];
    let Ok((1, sender, Some(server))) = companion_socket::receive(control, &mut marker) else {
        return false;
    };
    if marker != *b"B"
        || sender.pid != caller.pid
        || sender.uid != caller.uid
        || sender.gid != caller.gid
        || !is_datagram_socket(server.as_raw_fd())
        || !companion_socket::configure(server.as_raw_fd(), 0)
    {
        return false;
    }
    let pid = caller.pid;
    std::thread::Builder::new()
        .name("srx-hyos-broker".to_owned())
        .spawn(move || serve(server, pid, start_time))
        .is_ok()
}

fn is_datagram_socket(fd: RawFd) -> bool {
    let mut kind: libc::c_int = 0;
    let mut length = std::mem::size_of_val(&kind) as libc::socklen_t;
    // SAFETY: getsockopt writes one integer into kind and updates length.
    unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_TYPE,
            (&raw mut kind).cast(),
            &raw mut length,
        ) == 0
            && length as usize == std::mem::size_of_val(&kind)
            && kind == libc::SOCK_DGRAM
    }
}

fn serve(server: OwnedFd, spawner_pid: i32, start_time: u64) {
    let fd = server.as_raw_fd();
    loop {
        if proc_identity::process_start_time_ticks(spawner_pid) != Some(start_time) {
            return;
        }
        let mut poll_fd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: poll_fd is initialized and remains writable for the call.
        let ready = unsafe { libc::poll(&raw mut poll_fd, 1, 3000) };
        if ready < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return;
        }
        if ready == 0 {
            continue;
        }
        if poll_fd.revents & libc::POLLIN == 0 {
            return;
        }
        let mut marker = [0u8; 1];
        let Ok((1, sender, Some(connection))) = companion_socket::receive(fd, &mut marker) else {
            continue;
        };
        if marker != *b"H"
            || IN_FLIGHT
                .try_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                    (count < MAX_IN_FLIGHT).then_some(count + 1)
                })
                .is_err()
        {
            continue;
        }
        if std::thread::Builder::new()
            .name("srx-hyos-request".to_owned())
            .spawn(move || {
                let _permit = InFlight;
                crate::lifecycle::run_brokered_hyos_request(connection.as_raw_fd(), &sender);
            })
            .is_err()
        {
            IN_FLIGHT.fetch_sub(1, Ordering::Release);
        }
    }
}

struct InFlight;

impl Drop for InFlight {
    fn drop(&mut self) {
        IN_FLIGHT.fetch_sub(1, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    unsafe extern "C" fn connect_control(handle: *mut c_void) -> i32 {
        // SAFETY: this fixture passes the still-open control descriptor as the handle.
        unsafe { libc::dup(handle as usize as RawFd) }
    }

    #[test]
    fn broker_round_trip_reaches_hyos_request_validation() {
        // The real bootstrap is deliberately root-only, as it is on the device.
        assert_eq!(unsafe { libc::geteuid() }, 0);
        let (control, server) = socket_pair(libc::SOCK_STREAM).expect("control pair");
        let worker = std::thread::spawn(move || {
            crate::lifecycle::run_companion_pipeline(server.as_raw_fd());
        });
        let broker = prepare(connect_control, control.as_raw_fd() as usize as *mut c_void)
            .expect("root bootstrap");
        worker.join().expect("bootstrap worker");
        let raw = connect(broker.as_raw_fd()).expect("broker connection");
        // SAFETY: connect transfers ownership of the newly created stream descriptor.
        let client = unsafe { OwnedFd::from_raw_fd(raw) };
        assert!(companion_socket::send(client.as_raw_fd(), b"H", None));
        assert!(companion_socket::send(
            client.as_raw_fd(),
            &[0; crate::lifecycle::hyos_request::REQUEST_SIZE],
            None,
        ));
        let mut reply = [0xff; 4];
        assert!(fs::read_all_timeout(
            client.as_raw_fd(),
            &mut reply,
            Duration::from_secs(2)
        ));
        assert_eq!(
            i32::from_ne_bytes(reply),
            0,
            "empty identity must be rejected"
        );
    }

    #[test]
    fn bootstrap_requires_root_and_datagram_socket() {
        let untrusted = libc::ucred {
            pid: 1,
            uid: 10000,
            gid: 10000,
        };
        assert!(!accept_bootstrap(-1, &untrusted));
        let (datagram, _) = socket_pair(libc::SOCK_DGRAM).expect("datagram pair");
        let (stream, _) = socket_pair(libc::SOCK_STREAM).expect("stream pair");
        assert!(is_datagram_socket(datagram.as_raw_fd()));
        assert!(!is_datagram_socket(stream.as_raw_fd()));
    }

    #[test]
    fn broker_rejects_other_commands_and_mismatched_sender() {
        for (marker, wrong_pid) in [(b'M', false), (b'H', true)] {
            let (client, server) = socket_pair(libc::SOCK_STREAM).expect("stream pair");
            assert!(companion_socket::configure(server.as_raw_fd(), 2));
            let expected = libc::ucred {
                // SAFETY: these functions take no arguments and return the current credentials.
                pid: unsafe { libc::getpid() } + i32::from(wrong_pid),
                uid: unsafe { libc::geteuid() },
                gid: unsafe { libc::getegid() },
            };
            let worker = std::thread::spawn(move || {
                crate::lifecycle::run_brokered_hyos_request(server.as_raw_fd(), &expected);
            });
            assert!(companion_socket::send(client.as_raw_fd(), &[marker], None));
            let mut reply = [0xff; 4];
            assert!(fs::read_all_timeout(
                client.as_raw_fd(),
                &mut reply,
                Duration::from_secs(2)
            ));
            assert_eq!(i32::from_ne_bytes(reply), 0);
            worker.join().expect("broker worker");
        }
    }
}
