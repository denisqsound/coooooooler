use std::path::PathBuf;

pub const HELPER_SERVICE_LABEL: &str = "com.denisqsound.apple-silicon-fan-control.helper";

pub fn helper_install_dir() -> PathBuf {
    PathBuf::from("/Library/Application Support/AppleSiliconFanControl")
}

/// Lets a debug build run next to the installed app, against a stand-in helper.
/// Release builds always use the real sockets.
pub fn dev_socket_dir() -> Option<PathBuf> {
    if cfg!(debug_assertions) {
        std::env::var_os("COOOOOOOLER_DEV_SOCKET_DIR").map(PathBuf::from)
    } else {
        None
    }
}

pub fn helper_socket_path() -> PathBuf {
    if let Some(dir) = dev_socket_dir() {
        return dir.join("helper.sock");
    }
    PathBuf::from("/var/run/apple-silicon-fan-control-helper.sock")
}

pub fn helper_binary_path() -> PathBuf {
    helper_install_dir().join("apple-silicon-fan-control-helper")
}

pub fn helper_launch_daemon_plist_path() -> PathBuf {
    PathBuf::from(format!(
        "/Library/LaunchDaemons/{HELPER_SERVICE_LABEL}.plist"
    ))
}

pub fn helper_stdout_log_path() -> PathBuf {
    helper_install_dir().join("helper.stdout.log")
}

pub fn helper_stderr_log_path() -> PathBuf {
    helper_install_dir().join("helper.stderr.log")
}
