//! 有目录可见性规则时，应用代码必须在 companion 完成视图切换后才能运行。
//! 只把共享映射带到 post 阶段，避免在应用域读取 zygote 的 socket。

use super::{mount_request::send_mount_request, mount_timing::VISIBILITY_MOUNT_TIMEOUT};
use crate::zygisk::abi;
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd};
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::Instant;

const SIZE: usize = size_of::<AtomicI32>();
const SEALS: i32 = libc::F_SEAL_GROW | libc::F_SEAL_SHRINK | libc::F_SEAL_SEAL;

/// 每次请求独占一个字，初始为 0，挂载成功为 1，失败为 -1。
pub(super) struct VisibilityMount(*mut AtomicI32);

impl VisibilityMount {
    fn create() -> io::Result<File> {
        // SAFETY: 名称以 NUL 结尾，成功时返回本次请求独占的描述符。
        let fd = unsafe {
            libc::syscall(
                libc::SYS_memfd_create,
                c"srx-visibility".as_ptr(),
                libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: memfd_create 成功，所有权仅移交一次。
        let file = unsafe { File::from_raw_fd(fd as i32) };
        file.set_len(SIZE as u64)?;
        // SAFETY: 描述符在调用期间有效。固定长度后，任一端都无法截断已映射页。
        if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_ADD_SEALS, SEALS) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(file)
    }

    pub(super) fn map(file: &File) -> io::Result<Self> {
        let fd = file.as_raw_fd();
        // SAFETY: fcntl 仅读取传入描述符的封印位。
        if unsafe { libc::fcntl(fd, libc::F_GET_SEALS) } != SEALS
            || file.metadata()?.len() != SIZE as u64
        {
            return Err(io::Error::other("invalid visibility signal"));
        }
        // SAFETY: 只映射固定大小的共享字，内核返回页对齐地址，Drop 负责解绑。
        let address = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                SIZE,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd,
                0,
            )
        };
        if address == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(address.cast()))
    }

    pub(super) fn request(api: Option<&abi::Api>, payload: &str) -> io::Result<Self> {
        let file = Self::create()?;
        let signal = Self::map(&file)?;
        if !send_mount_request(api, payload, Some(file.as_raw_fd())) {
            return Err(io::Error::other("visibility mount request failed"));
        }
        Ok(signal)
    }

    pub(super) fn complete(&self, success: bool) {
        // SAFETY: 映射在 self 存活期间有效，只有伴生进程写入最终状态。
        unsafe {
            (*self.0).store(if success { 1 } else { -1 }, Ordering::Release);
            libc::syscall(libc::SYS_futex, self.0, libc::FUTEX_WAKE, 1);
        }
    }

    pub(super) fn wait(self) -> io::Result<()> {
        let deadline = Instant::now() + VISIBILITY_MOUNT_TIMEOUT;
        loop {
            // SAFETY: 映射在 self 存活期间有效，与伴生进程的 Release 写入配对。
            match unsafe { (*self.0).load(Ordering::Acquire) } {
                1 => return Ok(()),
                0 => {}
                _ => return Err(io::Error::other("visibility mount failed")),
            }
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return Err(io::ErrorKind::TimedOut.into());
            };
            let timeout = libc::timespec {
                tv_sec: remaining.as_secs() as _,
                tv_nsec: remaining.subsec_nanos() as _,
            };
            // SAFETY: 等待期间映射和超时结构均有效。值已改变时内核立即返回 EAGAIN。
            let result = unsafe {
                libc::syscall(
                    libc::SYS_futex,
                    self.0,
                    libc::FUTEX_WAIT,
                    0,
                    &raw const timeout,
                )
            };
            if result < 0 {
                let error = io::Error::last_os_error();
                if !matches!(error.raw_os_error(), Some(libc::EINTR | libc::EAGAIN)) {
                    return Err(error);
                }
            }
        }
    }
}

impl Drop for VisibilityMount {
    fn drop(&mut self) {
        // SAFETY: 本实例独占 map 返回的本进程地址范围。
        unsafe { libc::munmap(self.0.cast(), SIZE) };
    }
}

#[cfg(test)]
#[path = "../../tests/native-unit/visibility_mount.rs"]
mod tests;
