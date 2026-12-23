//! 属主修复需要同步查询包身份，独立接收以免阻塞日志与媒体请求归因。
use crate::metadata_repair;
use crate::platform::companion_socket;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixDatagram;

#[cfg(test)]
#[path = "../../tests/native-unit/owner_repair.rs"]
mod tests;

pub(super) fn start() -> io::Result<()> {
    let socket = UnixDatagram::bind_addr(&metadata_repair::owner_address()?)?;
    if !companion_socket::configure(socket.as_raw_fd(), 0) {
        return Err(io::Error::last_os_error());
    }
    std::thread::Builder::new()
        .name("srx-owner".into())
        .spawn(move || {
            loop {
                if let Err(error) = handle_request(&socket)
                    && error.kind() != io::ErrorKind::InvalidData
                {
                    log::warn!("writer owner socket receive failed error={}", error);
                    break;
                }
            }
        })?;
    Ok(())
}

fn handle_request(socket: &UnixDatagram) -> io::Result<()> {
    let sock = socket.as_raw_fd();
    let mut payload = [0; 4];
    // SAFETY: sockaddr_un 仅含整数和字节数组，零初始化有效。
    let mut peer: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    let (size, sender, file, length) =
        companion_socket::receive_message(sock, &mut payload, Some(&mut peer))?;
    if length as usize <= size_of::<libc::sa_family_t>() + 1
        || length as usize > size_of_val(&peer)
        || i32::from(peer.sun_family) != libc::AF_UNIX
        || peer.sun_path[0] != 0
    {
        return Ok(());
    }
    // 探测包只用于让客户端确认服务身份。实际请求的 UID 和 FD 必须在同一报文中核验。
    let reply = match (size, file) {
        (1, None) if payload[0] == b'F' => b'F',
        (4, Some(file)) => u8::from(metadata_repair::fchown_for_writer(
            sender.uid,
            file,
            i32::from_ne_bytes(payload),
        )),
        _ => 0,
    };
    // SAFETY: 仅向本次接收的抽象地址回一个字节，调用方退出或队列满时直接丢弃。
    unsafe {
        libc::sendto(
            sock,
            (&raw const reply).cast(),
            1,
            libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL,
            (&raw const peer).cast(),
            length,
        );
    }
    Ok(())
}
