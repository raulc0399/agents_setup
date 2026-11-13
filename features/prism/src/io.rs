//! Bounded connections and writes for private Unix transports.
use std::io::{self, ErrorKind};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

pub(crate) fn connect_unix(path: &Path) -> io::Result<UnixStream> {
    let bytes = path.as_os_str().as_bytes();
    // SAFETY: zero is valid for the plain C Unix socket address structure.
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    if bytes.is_empty() || bytes.len() >= address.sun_path.len() || bytes.contains(&0) {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "invalid native Unix socket path",
        ));
    }
    address.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (target, byte) in address.sun_path.iter_mut().zip(bytes) {
        *target = *byte as libc::c_char;
    }
    // SOCK_NONBLOCK makes a full Unix listener queue fail promptly instead of blocking.
    // SAFETY: socket takes constants and returns a fresh descriptor or -1.
    let descriptor = unsafe {
        libc::socket(
            libc::AF_UNIX,
            libc::SOCK_STREAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
            0,
        )
    };
    if descriptor < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the fresh descriptor is owned exactly once, including all error paths.
    let descriptor = unsafe { OwnedFd::from_raw_fd(descriptor) };
    let length = std::mem::offset_of!(libc::sockaddr_un, sun_path) + bytes.len() + 1;
    // SAFETY: the address pointer and length refer to the initialized pathname structure.
    if unsafe {
        libc::connect(
            descriptor.as_raw_fd(),
            (&address as *const libc::sockaddr_un).cast(),
            length as libc::socklen_t,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    let stream = UnixStream::from(descriptor);
    stream.set_nonblocking(false)?;
    Ok(stream)
}

pub(crate) fn remaining(deadline: Instant) -> io::Result<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|remaining| !remaining.is_zero())
        .ok_or_else(|| io::Error::new(ErrorKind::TimedOut, "Unix transport deadline exceeded"))
}

/// A blocking send may keep progressing past SO_SNDTIMEO; poll nonblocking sends instead.
pub(crate) fn write_with_deadline(
    stream: &UnixStream,
    bytes: &[u8],
    deadline: Instant,
) -> io::Result<usize> {
    if bytes.is_empty() {
        return Ok(0);
    }
    loop {
        remaining(deadline)?;
        // SAFETY: the descriptor is live and the byte slice remains valid for this call.
        let written = unsafe {
            libc::send(
                stream.as_raw_fd(),
                bytes.as_ptr().cast(),
                bytes.len(),
                libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL,
            )
        };
        if written >= 0 {
            return Ok(written as usize);
        }
        match io::Error::last_os_error() {
            error if error.kind() == ErrorKind::Interrupted => continue,
            error if error.kind() == ErrorKind::WouldBlock => {}
            error => return Err(error),
        }
        let timeout_ms = remaining(deadline)?.as_millis().clamp(1, i32::MAX as u128) as i32;
        let mut descriptor = libc::pollfd {
            fd: stream.as_raw_fd(),
            events: libc::POLLOUT,
            revents: 0,
        };
        // SAFETY: one valid pollfd is supplied; poll does not retain its pointer.
        let ready = unsafe { libc::poll(&mut descriptor, 1, timeout_ms) };
        if ready == 0 {
            return Err(io::Error::new(
                ErrorKind::TimedOut,
                "Unix write deadline exceeded",
            ));
        }
        if ready < 0 {
            let error = io::Error::last_os_error();
            if error.kind() != ErrorKind::Interrupted {
                return Err(error);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;
    use std::sync::mpsc;
    use std::thread;

    #[test]
    fn full_unix_listener_backlog_fails_promptly() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("full.sock");
        let listener = UnixListener::bind(&path).unwrap();
        // SAFETY: the valid listener descriptor is reconfigured to the smallest queue.
        assert_eq!(unsafe { libc::listen(listener.as_raw_fd(), 0) }, 0);
        let queued = UnixStream::connect(&path).unwrap();
        let (sender, receiver) = mpsc::channel();
        let task = thread::spawn(move || {
            let result = connect_unix(&path);
            let _ = sender.send(result.is_err());
        });
        let bounded = receiver.recv_timeout(Duration::from_millis(250));
        // Release a previously blocking connect before asserting, so failure never leaks a thread.
        drop(listener.accept().unwrap());
        drop(queued);
        drop(listener);
        task.join().unwrap();
        assert_eq!(
            bounded.ok(),
            Some(true),
            "full backlog blocked connect beyond its deadline"
        );
    }
}
