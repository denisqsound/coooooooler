use crate::{
    fan_control::{ControlLease, apply_plan_direct, release_fans},
    helper_paths::helper_socket_path,
    helper_protocol::{HelperRequest, HelperResponse, HelperStatus},
    platform::is_root,
    signals,
    smc_controller::AppleSmc,
};
use anyhow::{Context, Result, bail};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::{
        fd::{AsRawFd, RawFd},
        unix::{
            fs::PermissionsExt,
            net::{UnixListener, UnixStream},
        },
    },
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// A client that connects and then stalls must not keep the lease from expiring.
const CLIENT_TIMEOUT: Duration = Duration::from_secs(3);

enum Activity {
    Connection,
    Timeout,
    Terminated,
}

pub fn serve(socket_path: Option<PathBuf>) -> Result<()> {
    if !is_root() {
        bail!("helper must run as root");
    }

    let termination_fd = signals::termination_fd()?;
    let socket_path = socket_path.unwrap_or_else(helper_socket_path);
    if socket_path.exists() {
        fs::remove_file(&socket_path).with_context(|| {
            format!(
                "failed to remove stale helper socket `{}`",
                socket_path.display()
            )
        })?;
    }

    let listener = UnixListener::bind(&socket_path)
        .with_context(|| format!("failed to bind helper socket `{}`", socket_path.display()))?;
    fs::set_permissions(&socket_path, fs::Permissions::from_mode(0o666)).with_context(|| {
        format!(
            "failed to set helper socket permissions `{}`",
            socket_path.display()
        )
    })?;
    // `poll` decides when to accept; accepting must not block if the client is
    // already gone by then.
    listener
        .set_nonblocking(true)
        .context("failed to make helper socket non-blocking")?;

    let smc = AppleSmc::connect().context("failed to connect to AppleSMC in helper")?;
    let mut lease = ControlLease::default();

    loop {
        let timeout = lease.time_left(Instant::now());
        match wait_for_activity(listener.as_raw_fd(), termination_fd, timeout)? {
            Activity::Connection => match listener.accept() {
                Ok((stream, _)) => serve_client(&smc, &socket_path, stream, &mut lease),
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(err) => eprintln!("helper accept failed: {err}"),
            },
            Activity::Timeout => {}
            Activity::Terminated => {
                // Nobody else can write to SMC once the helper is gone.
                let fans = lease.take_all();
                if !fans.is_empty() {
                    release_fans(&smc, fans)?;
                }
                let _ = fs::remove_file(&socket_path);
                return Ok(());
            }
        }

        if let Some(fans) = lease.take_expired(Instant::now()) {
            eprintln!("app stopped responding, returning fans {fans:?} to macOS");
            if let Err(err) = release_fans(&smc, fans.iter().copied()) {
                eprintln!("{err}");
                lease.retry(fans, Instant::now());
            }
        }
    }
}

fn wait_for_activity(
    listener_fd: RawFd,
    termination_fd: RawFd,
    timeout: Option<Duration>,
) -> Result<Activity> {
    let mut fds = [termination_fd, listener_fd].map(|fd| libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    });
    // Rounded up, so that the lease really is over when `poll` times out.
    let timeout_ms = timeout.map_or(-1, |timeout| {
        i32::try_from(timeout.as_millis() + 1).unwrap_or(i32::MAX)
    });

    // SAFETY: `fds` is a valid array for the duration of the call.
    let ready = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout_ms) };
    if ready < 0 {
        let err = std::io::Error::last_os_error();
        // The signal that interrupted `poll` is in the pipe on the next round.
        if err.kind() == std::io::ErrorKind::Interrupted {
            return Ok(Activity::Timeout);
        }
        return Err(err).context("failed to wait for helper requests");
    }

    Ok(if fds[0].revents != 0 {
        Activity::Terminated
    } else if fds[1].revents != 0 {
        Activity::Connection
    } else {
        Activity::Timeout
    })
}

fn serve_client(
    smc: &AppleSmc,
    socket_path: &Path,
    mut stream: UnixStream,
    lease: &mut ControlLease,
) {
    let response = match read_request(&mut stream) {
        Ok(request) => handle_request(smc, socket_path, request, lease),
        Err(err) => HelperResponse::err(err.to_string()),
    };
    let _ = write_response(&mut stream, &response);
}

fn read_request(stream: &mut UnixStream) -> Result<HelperRequest> {
    // Accepted sockets inherit the non-blocking flag on macOS.
    stream
        .set_nonblocking(false)
        .and_then(|()| stream.set_read_timeout(Some(CLIENT_TIMEOUT)))
        .and_then(|()| stream.set_write_timeout(Some(CLIENT_TIMEOUT)))
        .context("failed to configure helper connection")?;

    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader
        .read_line(&mut line)
        .context("failed to read helper request line")?;
    if line.trim().is_empty() {
        bail!("helper request was empty");
    }
    let request =
        serde_json::from_str::<HelperRequest>(line.trim()).context("failed to parse request")?;
    Ok(request)
}

fn write_response(stream: &mut UnixStream, response: &HelperResponse) -> Result<()> {
    let payload = serde_json::to_vec(response).context("failed to encode helper response")?;
    stream
        .write_all(&payload)
        .context("failed to write helper response")?;
    stream
        .write_all(b"\n")
        .context("failed to terminate helper response")?;
    stream.flush().context("failed to flush helper response")
}

fn handle_request(
    smc: &AppleSmc,
    socket_path: &Path,
    request: HelperRequest,
    lease: &mut ControlLease,
) -> HelperResponse {
    match request {
        HelperRequest::Ping | HelperRequest::ReadStatus => {
            HelperResponse::ok_with_status("helper is running", helper_status(socket_path))
        }
        HelperRequest::ApplyPlan { plan, lease_ms } => {
            let duration = lease_ms.map(Duration::from_millis);
            let result = apply_plan_direct(smc, &plan);
            // A failed plan can still have switched some fans to manual, so it
            // counts. A failed release does not: those fans stay on the lease.
            if result.is_ok() || !plan.is_release() {
                lease.record(&plan, duration, Instant::now());
            }
            match result {
                Ok(()) => HelperResponse::ok("plan applied"),
                Err(err) => HelperResponse::err(err.to_string()),
            }
        }
    }
}

fn helper_status(socket_path: &Path) -> HelperStatus {
    HelperStatus {
        version: env!("CARGO_PKG_VERSION").to_owned(),
        socket_path: socket_path.display().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixStream;

    #[test]
    fn poll_reports_timeout_connection_and_termination() {
        let (listener, client) = UnixStream::pair().unwrap();
        let (termination, signal) = UnixStream::pair().unwrap();
        let wait = || {
            wait_for_activity(
                listener.as_raw_fd(),
                termination.as_raw_fd(),
                Some(Duration::from_millis(5)),
            )
            .unwrap()
        };

        assert!(matches!(wait(), Activity::Timeout));
        (&client).write_all(b"x").unwrap();
        assert!(matches!(wait(), Activity::Connection));
        (&signal).write_all(b"x").unwrap();
        assert!(matches!(wait(), Activity::Terminated));
    }
}
