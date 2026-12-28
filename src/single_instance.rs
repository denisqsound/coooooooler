use anyhow::{Context, Result, anyhow};
use directories::ProjectDirs;
use std::{
    fs::{self, File},
    io::{BufRead, BufReader, Write},
    os::unix::net::{UnixListener, UnixStream},
    path::PathBuf,
    process::Command,
    sync::{
        Arc, OnceLock,
        mpsc::{self, Receiver},
    },
    thread,
};

type ActivationCallback = Arc<OnceLock<Box<dyn Fn() + Send + Sync>>>;

pub struct SingleInstanceGuard {
    _pid_file: Option<File>,
    _pid_file_path: PathBuf,
    activation_socket_path: PathBuf,
    activation_rx: Receiver<()>,
    on_activation: ActivationCallback,
}

impl SingleInstanceGuard {
    /// Returns `None` if the app is already running. With `activate` the running
    /// copy shows its window.
    pub fn acquire(activate: bool) -> Result<Option<Self>> {
        let pid_file_path = pid_file_path()?;
        if let Some(parent) = pid_file_path.parent() {
            fs::create_dir_all(parent).with_context(|| {
                format!("failed to create lock directory `{}`", parent.display())
            })?;
        }

        if contact_existing_instance(activate)? {
            return Ok(None);
        }

        let activation_socket_path = activation_socket_path()?;
        let on_activation = ActivationCallback::default();
        let activation_rx =
            match start_activation_listener(&activation_socket_path, Arc::clone(&on_activation)) {
                Ok(rx) => rx,
                Err(err) => {
                    if is_addr_in_use_error(&err) && contact_existing_instance(activate)? {
                        return Ok(None);
                    }
                    return Err(err);
                }
            };

        let pid_file = File::create(&pid_file_path)
            .with_context(|| format!("failed to create pid file `{}`", pid_file_path.display()))
            .ok();
        if let Some(mut file) = pid_file.as_ref() {
            let _ = file.write_all(format!("pid={}\n", std::process::id()).as_bytes());
        }

        Ok(Some(Self {
            _pid_file: pid_file,
            _pid_file_path: pid_file_path,
            activation_socket_path,
            activation_rx,
            on_activation,
        }))
    }

    /// Registers a callback for when the app is started again. A hidden window
    /// does not look for pending activations on its own.
    pub fn on_activation(&self, callback: impl Fn() + Send + Sync + 'static) {
        let _ = self.on_activation.set(Box::new(callback));
    }

    pub fn take_pending_activations(&self) -> usize {
        let mut count = 0;
        while self.activation_rx.try_recv().is_ok() {
            count += 1;
        }
        count
    }
}

pub fn show_already_running_notice() {
    let _ = Command::new("osascript")
        .arg("-e")
        .arg(
            r#"display alert "coooooooler" message "Another instance is already running." as warning"#,
        )
        .spawn();
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.activation_socket_path);
        let _ = fs::remove_file(&self._pid_file_path);
    }
}

fn pid_file_path() -> Result<PathBuf> {
    let project_dirs = ProjectDirs::from("com", "denisqsound", "apple-silicon-fan-control")
        .context("failed to resolve Application Support directory for instance pid file")?;
    Ok(project_dirs.config_dir().join("app.lock"))
}

fn activation_socket_path() -> Result<PathBuf> {
    if let Some(dir) = crate::helper_paths::dev_socket_dir() {
        return Ok(dir.join("app.sock"));
    }
    Ok(PathBuf::from(format!(
        "/tmp/apple-silicon-fan-control-{}.sock",
        unsafe { libc::geteuid() }
    )))
}

fn start_activation_listener(
    socket_path: &PathBuf,
    on_activation: ActivationCallback,
) -> Result<Receiver<()>> {
    if socket_path.exists() {
        let _ = fs::remove_file(socket_path);
    }

    let listener = UnixListener::bind(socket_path).with_context(|| {
        format!(
            "failed to bind activation socket `{}`",
            socket_path.display()
        )
    })?;
    let (tx, rx) = mpsc::channel();

    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else {
                continue;
            };

            let mut line = String::new();
            let mut reader = BufReader::new(stream);
            if reader.read_line(&mut line).is_ok() && line.trim() == "activate" {
                let _ = tx.send(());
                if let Some(on_activation) = on_activation.get() {
                    on_activation();
                }
            }
        }
    });

    Ok(rx)
}

fn contact_existing_instance(activate: bool) -> Result<bool> {
    match UnixStream::connect(activation_socket_path()?) {
        Ok(mut stream) => {
            // The running copy ignores every message but "activate".
            let message: &[u8] = if activate { b"activate\n" } else { b"hello\n" };
            stream
                .write_all(message)
                .and_then(|()| stream.flush())
                .context("failed to contact the running app")?;
            Ok(true)
        }
        // No socket, or one left behind by a crash.
        Err(err)
            if matches!(
                err.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
            ) =>
        {
            Ok(false)
        }
        Err(err) => Err(anyhow!(err)).context("failed to connect to activation socket"),
    }
}

fn is_addr_in_use_error(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .map(|io_err| io_err.kind() == std::io::ErrorKind::AddrInUse)
            .unwrap_or(false)
    })
}
