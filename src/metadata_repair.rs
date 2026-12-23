//! 自动路径元数据修正的实验开关与共享属主修复实现。
//!
//! 特化结束后 Zygisk 的表和回调都可能失效。代写钩子通过守护进程修复属主，
//! 旧版 companion 请求与守护进程共用同一套发送者、文件和目标包校验。

use crate::platform::{companion_socket, packages, user_id_from_uid};
use std::io;
use std::os::android::net::SocketAddrExt;
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::{SocketAddr, UnixDatagram};
use std::time::Duration;

#[cfg(test)]
#[path = "../tests/native-unit/writer_path.rs"]
mod tests;

/// 是否允许模块自动调整重定向后端的 owner、group 和 mode。
///
/// 正式构建未设置该环境变量，保持历史行为；实验 CI 构建设置为 `1`，
/// 用于验证只依靠路径重定向、挂载隔离和系统调用策略时的兼容性。
#[inline]
pub(crate) const fn enabled() -> bool {
    !cfg!(srx_no_path_metadata_repair)
}

pub(crate) fn owner_address() -> io::Result<SocketAddr> {
    SocketAddr::from_abstract_name(b"storage.redirect.x.owner")
}

pub(crate) fn request_fchown(fd: RawFd, uid: i32) -> bool {
    fd >= 0 && uid >= 0 && owner_address().is_ok_and(|addr| request_at(&addr, fd, uid))
}

/// 每次请求使用独立连接，避免并发应答串线和守护进程重启后复用失效套接字。
/// 抽象地址可被抢占，先在已连接的套接字上核验 root 回包，再传递文件描述符。
pub(crate) fn request_at(addr: &SocketAddr, fd: RawFd, uid: i32) -> bool {
    let Ok(socket) = UnixDatagram::unbound() else {
        return false;
    };
    let sock = socket.as_raw_fd();
    // 媒体服务的工作线程同步等待，每轮等候都要有界，队列满时直接返回。
    companion_socket::configure(sock, 0)
        && socket
            .set_read_timeout(Some(Duration::from_millis(100)))
            .is_ok()
        && socket.connect_addr(addr).is_ok()
        && companion_socket::try_send(sock, b"F", None)
        && root_reply(sock, b'F')
        && companion_socket::try_send(sock, &uid.to_ne_bytes(), Some(fd))
        && root_reply(sock, 1)
}

fn root_reply(sock: RawFd, expected: u8) -> bool {
    let mut reply = [0];
    matches!(companion_socket::receive(sock, &mut reply), Ok((1, sender, None))
        if sender.uid == 0 && reply[0] == expected)
}

pub(crate) fn fchown_for_writer(sender_uid: u32, file: OwnedFd, uid: i32) -> bool {
    if !enabled() || uid < 0 {
        return false;
    }
    // 先验证发送者，再访问其传入的文件，避免未授权的慢速挂载阻塞修复线程。
    let authorized = sender_uid == 0
        || i32::try_from(sender_uid).is_ok_and(|sender| {
            packages::packages_for_uid(sender).is_ok_and(|packages| {
                packages
                    .iter()
                    .any(|package| crate::redirect::policy::is_system_writer_package(package))
            })
        });
    if !authorized {
        return false;
    }
    let file = std::fs::File::from(file);
    let Ok(target) = std::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd())) else {
        return false;
    };
    let Some(path) = target.to_str() else {
        return false;
    };
    let Ok(metadata) = file.metadata() else {
        return false;
    };
    // 小米 15 Pro 上新建文件的 /proc/self/fd 链接可能立即带有 (deleted)，
    // 即使文件仍有目录项。仅对直连后端核对设备号与 inode，拒绝已删除或被替换的目标。
    let Some(path) = linked_writer_path(path, &metadata) else {
        return false;
    };
    let Some(package) = crate::companion_policy::chown_target_package(path, uid, metadata.mode())
    else {
        return false;
    };
    if packages::uid_for_package(&package, user_id_from_uid(uid))
        .ok()
        .flatten()
        != Some(uid)
    {
        return false;
    }
    // SAFETY: 只操作已核验且仍由本次请求持有的描述符，保留原组。
    let result = unsafe { libc::fchown(file.as_raw_fd(), uid.cast_unsigned(), u32::MAX) };
    if result != 0 {
        log::warn!(
            "writer fchown failed uid={} errno={}",
            uid,
            crate::platform::errno::last()
        );
    }
    result == 0
}

fn linked_writer_path<'a>(path: &'a str, metadata: &std::fs::Metadata) -> Option<&'a str> {
    if metadata.nlink() == 0 {
        return None;
    }
    let Some(linked) = path.strip_suffix(" (deleted)") else {
        return Some(path);
    };
    if !linked.starts_with("/data/media/") {
        return None;
    }
    let current = std::fs::symlink_metadata(linked).ok()?;
    (current.dev() == metadata.dev() && current.ino() == metadata.ino()).then_some(linked)
}
