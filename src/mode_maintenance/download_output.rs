use super::{isolated_read, IsolatedReadAdmission};
use anyhow::Result;
use nix::libc;
use std::{
    io::{self, Write},
    os::fd::{AsRawFd, BorrowedFd},
    time::Instant,
};

/// Own the Store and mode leases until the last bounded output operation.
pub(super) fn write(
    admitted: IsolatedReadAdmission,
    fd: BorrowedFd<'_>,
    send: impl FnOnce(
        &IsolatedReadAdmission,
        &mut dyn Write,
    ) -> Result<Result<()>, isolated_read::Failure>,
) -> Result<()> {
    let mut output = DeadlineOutput::new(fd, admitted.deadline)?;
    match send(&admitted, &mut output) {
        Ok(stream) => stream,
        Err(failure) => admitted.refusal(failure).write_to(&mut output),
    }
}

/// The CLI owns stdout for this command. Bypass its line buffer so a flush
/// cannot block or retry buffered bytes after the Store lease is released.
pub(super) struct DeadlineOutput<'a> {
    fd: BorrowedFd<'a>,
    previous_flags: Option<libc::c_int>,
    deadline: Instant,
}

impl<'a> DeadlineOutput<'a> {
    pub(super) fn new(fd: BorrowedFd<'a>, deadline: Instant) -> io::Result<Self> {
        let flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFL) };
        if flags < 0 {
            return Err(io::Error::last_os_error());
        }
        let previous_flags = if flags & libc::O_NONBLOCK == 0 {
            if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
                return Err(io::Error::last_os_error());
            }
            Some(flags)
        } else {
            None
        };
        Ok(Self {
            fd,
            previous_flags,
            deadline,
        })
    }

    fn remaining(&self) -> io::Result<std::time::Duration> {
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        Ok(remaining)
    }

    fn wait_writable(&self) -> io::Result<()> {
        loop {
            let remaining = self.remaining()?;
            let timeout = (remaining.as_millis() + 1).min(libc::c_int::MAX as u128) as libc::c_int;
            let mut fd = libc::pollfd {
                fd: self.fd.as_raw_fd(),
                events: libc::POLLOUT,
                revents: 0,
            };
            let ready = unsafe { libc::poll(&mut fd, 1, timeout) };
            if ready > 0 {
                if fd.revents & libc::POLLNVAL != 0 {
                    return Err(io::Error::from_raw_os_error(libc::EBADF));
                }
                if fd.revents & (libc::POLLERR | libc::POLLHUP) != 0 {
                    return Err(io::ErrorKind::BrokenPipe.into());
                }
                return Ok(());
            }
            if ready < 0 {
                let error = io::Error::last_os_error();
                if error.kind() != io::ErrorKind::Interrupted {
                    return Err(error);
                }
            }
        }
    }
}

impl Write for DeadlineOutput<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        loop {
            self.remaining()?;
            let count =
                unsafe { libc::write(self.fd.as_raw_fd(), bytes.as_ptr().cast(), bytes.len()) };
            if count >= 0 {
                return Ok(count as usize);
            }
            let error = io::Error::last_os_error();
            match error.kind() {
                io::ErrorKind::Interrupted => {}
                io::ErrorKind::WouldBlock => self.wait_writable()?,
                _ => return Err(error),
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        self.remaining().map(|_| ())
    }
}

impl Drop for DeadlineOutput<'_> {
    fn drop(&mut self) {
        if let Some(flags) = self.previous_flags {
            let _ = unsafe { libc::fcntl(self.fd.as_raw_fd(), libc::F_SETFL, flags) };
        }
    }
}
