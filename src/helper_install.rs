use crate::{
    helper_client::HelperClient,
    helper_paths::{
        HELPER_SERVICE_LABEL, helper_binary_path, helper_install_dir,
        helper_launch_daemon_plist_path, helper_socket_path, helper_stderr_log_path,
        helper_stdout_log_path,
    },
    platform::is_root,
};
use anyhow::{Context, Result, anyhow, bail};
use std::{
    fs,
    os::unix::fs::{PermissionsExt, chown},
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, Instant},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HelperAction {
    Install,
    Uninstall,
}

pub fn install_helper(source_binary: Option<&Path>) -> Result<()> {
    ensure_root()?;

    let source_binary = resolve_helper_source_binary(source_binary)?;
    let install_dir = helper_install_dir();
    fs::create_dir_all(&install_dir)
        .with_context(|| format!("failed to create `{}`", install_dir.display()))?;

    let installed_binary = helper_binary_path();
    replace_binary(&source_binary, &installed_binary)?;

    let plist_path = helper_launch_daemon_plist_path();
    fs::write(
        &plist_path,
        launch_daemon_plist(&installed_binary, &helper_socket_path()),
    )
    .with_context(|| format!("failed to write plist `{}`", plist_path.display()))?;

    let _ = run_launchctl(["bootout", "system", plist_path.to_string_lossy().as_ref()]);
    bootstrap_service(&plist_path)?;
    wait_until_reachable()
}

/// Installs the new binary next to the old one and renames it into place.
///
/// Overwriting a binary that is running makes macOS kill it on the next launch,
/// because the kernel keeps the code signature it has seen for that file.
fn replace_binary(source: &Path, destination: &Path) -> Result<()> {
    let staged = destination.with_extension("new");
    let _ = fs::remove_file(&staged);

    fs::copy(source, &staged)
        .with_context(|| {
            format!(
                "failed to copy helper binary from `{}` to `{}`",
                source.display(),
                staged.display()
            )
        })
        .and_then(|_| {
            // Copying as root keeps the owner of the source file. The helper runs
            // as root, so nobody else may be able to rewrite it.
            chown(&staged, Some(0), Some(0))
                .with_context(|| format!("failed to make root the owner of `{}`", staged.display()))
        })
        .and_then(|()| {
            fs::set_permissions(&staged, fs::Permissions::from_mode(0o755)).with_context(|| {
                format!(
                    "failed to make helper binary executable `{}`",
                    staged.display()
                )
            })
        })
        .and_then(|()| {
            fs::rename(&staged, destination)
                .with_context(|| format!("failed to replace `{}`", destination.display()))
        })
        .inspect_err(|_| {
            let _ = fs::remove_file(&staged);
        })
}

/// launchd refuses to load a service while the previous instance is still
/// shutting down, which takes a moment now that it releases the fans first.
fn bootstrap_service(plist_path: &Path) -> Result<()> {
    let plist = plist_path.to_string_lossy();
    let mut attempt = 0;
    loop {
        match run_launchctl(["bootstrap", "system", plist.as_ref()]) {
            Ok(()) => return Ok(()),
            Err(err) if attempt >= 20 => return Err(err),
            Err(_) => {
                attempt += 1;
                thread::sleep(Duration::from_millis(250));
            }
        }
    }
}

fn wait_until_reachable() -> Result<()> {
    let client = HelperClient::system();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match client.ping() {
            Ok(_) => return Ok(()),
            Err(err) if Instant::now() >= deadline => {
                return Err(err).context("helper was installed but does not respond");
            }
            Err(_) => thread::sleep(Duration::from_millis(100)),
        }
    }
}

pub fn uninstall_helper() -> Result<()> {
    ensure_root()?;

    let plist_path = helper_launch_daemon_plist_path();
    let _ = run_launchctl(["bootout", "system", plist_path.to_string_lossy().as_ref()]);

    for path in [
        helper_socket_path(),
        helper_binary_path(),
        helper_stdout_log_path(),
        helper_stderr_log_path(),
        plist_path,
    ] {
        if path.exists() {
            let _ = fs::remove_file(&path);
        }
    }

    let install_dir = helper_install_dir();
    if install_dir.exists() {
        let _ = fs::remove_dir(&install_dir);
    }

    Ok(())
}

pub fn helper_install_status() -> Result<String> {
    let client = HelperClient::system();
    let installed = helper_binary_path().exists();
    let plist = helper_launch_daemon_plist_path().exists();
    let socket = client.socket_path().exists();

    let helper_state = match client.ping() {
        Ok(status) => format!("running via socket {}", status.socket_path),
        Err(err) => format!("not reachable ({err})"),
    };

    Ok(format!(
        "installed_binary={} plist={} socket={} helper={}",
        bool_word(installed),
        bool_word(plist),
        bool_word(socket),
        helper_state
    ))
}

fn ensure_root() -> Result<()> {
    if is_root() {
        Ok(())
    } else {
        bail!("helper installation requires root privileges")
    }
}

fn resolve_helper_source_binary(source_binary: Option<&Path>) -> Result<PathBuf> {
    if let Some(source_binary) = source_binary {
        if source_binary.exists() {
            return Ok(source_binary.to_path_buf());
        }
        bail!("helper binary `{}` does not exist", source_binary.display());
    }

    let current_exe = std::env::current_exe().context("failed to locate current executable")?;
    let candidate = current_exe.with_file_name("apple-silicon-fan-control-helper");
    if candidate.exists() {
        return Ok(candidate);
    }

    if current_exe
        .file_name()
        .and_then(|value| value.to_str())
        .map(|value| value == "apple-silicon-fan-control-helper")
        .unwrap_or(false)
    {
        return Ok(current_exe);
    }

    Err(anyhow!(
        "could not find `apple-silicon-fan-control-helper` next to `{}`; pass `--helper-binary` explicitly",
        current_exe.display()
    ))
}

fn run_launchctl<const N: usize>(args: [&str; N]) -> Result<()> {
    let output = Command::new("launchctl")
        .args(args)
        .output()
        .context("failed to spawn launchctl")?;

    if output.status.success() {
        return Ok(());
    }

    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    Err(anyhow!(
        "launchctl {:?} failed with status {}: {} {}",
        args,
        output.status,
        stdout.trim(),
        stderr.trim()
    ))
}

fn launch_daemon_plist(installed_binary: &Path, socket_path: &Path) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{label}</string>
  <key>ProgramArguments</key>
  <array>
    <string>{binary}</string>
    <string>--socket</string>
    <string>{socket}</string>
  </array>
  <key>KeepAlive</key>
  <true/>
  <key>RunAtLoad</key>
  <true/>
  <key>StandardOutPath</key>
  <string>{stdout_log}</string>
  <key>StandardErrorPath</key>
  <string>{stderr_log}</string>
</dict>
</plist>
"#,
        label = HELPER_SERVICE_LABEL,
        binary = installed_binary.display(),
        socket = socket_path.display(),
        stdout_log = helper_stdout_log_path().display(),
        stderr_log = helper_stderr_log_path().display(),
    )
}

/// Installs or removes the helper on behalf of a regular user. macOS asks for an
/// administrator password. Returns `false` if the user dismissed that prompt.
pub fn request_helper_action(action: HelperAction) -> Result<bool> {
    if action == HelperAction::Install {
        resolve_helper_source_binary(None)?;
    }
    if is_root() {
        return match action {
            HelperAction::Install => install_helper(None),
            HelperAction::Uninstall => uninstall_helper(),
        }
        .map(|()| true);
    }

    let current_exe =
        std::env::current_exe().context("failed to locate the current application binary")?;
    let (flag, prompt) = match action {
        HelperAction::Install => (
            "--install-helper",
            "coooooooler needs a background helper to change fan speeds.",
        ),
        HelperAction::Uninstall => (
            "--uninstall-helper",
            "coooooooler wants to remove its background helper.",
        ),
    };
    let shell_command = format!("{} {flag}", shell_quote(&current_exe.to_string_lossy()));
    let script = format!(
        "do shell script \"{}\" with prompt \"{}\" with administrator privileges",
        applescript_escape(&shell_command),
        applescript_escape(prompt)
    );

    let output = Command::new("osascript")
        .arg("-e")
        .arg(script)
        .output()
        .context("failed to ask for administrator access")?;
    if output.status.success() {
        return Ok(true);
    }

    let stderr = String::from_utf8_lossy(&output.stderr);
    // -128 is AppleScript's userCanceledErr.
    if stderr.contains("(-128)") {
        return Ok(false);
    }
    bail!("{}", stderr.trim())
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r#"'\''"#))
}

fn applescript_escape(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

fn bool_word(value: bool) -> &'static str {
    if value { "yes" } else { "no" }
}
