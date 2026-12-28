//! Steers the fans on a background thread.
//!
//! The window and the menu bar only show the engine's state and change its
//! settings. That keeps the fans under control while the window is closed, and
//! slow SMC or helper calls never freeze the interface.

use crate::{
    app_settings::{AppSettings, FanControlMode},
    config::{HysteresisState, TargetSelector},
    control_backend::ControlBackend,
    fan_control::{CONTROL_LEASE, FanControlPlan},
    heat::{HeatMeter, HeatSource},
    helper_client::HelperClient,
    helper_install::{HelperAction, request_helper_action},
    helper_paths::helper_binary_path,
    platform::{SystemInfo, detect_system_info, is_root},
    policy,
    runtime::{
        SensorSnapshot, read_sensor_snapshots_best_effort, reduce_target_temperature,
        resolve_profile_sensors, resolve_target_sensors,
    },
    sensor_profile::{SensorProfile, profile_for_model},
    smc_controller::{AppleSmc, FanInfo},
};
use anyhow::{Context, Result};
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex, MutexGuard, OnceLock,
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
    },
    thread,
    time::{Duration, Instant},
};

pub const REFRESH_INTERVAL_RANGE_MS: std::ops::RangeInclusive<u64> = 500..=5000;

/// Dragging a control changes the settings many times per second. Neither the
/// hardware nor the settings file should see every step.
const MIN_TICK_SPACING: Duration = Duration::from_millis(100);
const SAVE_DELAY: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Access {
    #[default]
    Unknown,
    /// Temperatures and speeds can be read, but not changed.
    ReadOnly {
        helper_installed: bool,
    },
    /// The helper works but comes from another version of the app.
    OutdatedHelper {
        version: String,
    },
    Full,
}

impl Access {
    pub fn can_control(&self) -> bool {
        matches!(self, Self::Full | Self::OutdatedHelper { .. })
    }
}

#[derive(Debug, Clone)]
pub struct FanStatus {
    pub info: FanInfo,
    /// Temperature the fan follows, or the hottest sensor if it follows none.
    pub temp_c: Option<f64>,
    pub requested_rpm: Option<u32>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    pub system: Option<SystemInfo>,
    pub profile: Option<&'static SensorProfile>,
    pub settings: AppSettings,
    pub fans: Vec<FanStatus>,
    pub sensors: Vec<SensorSnapshot>,
    /// Apps that use the most power, the hottest first. `None` until measured.
    pub heat_sources: Option<Vec<HeatSource>>,
    pub access: Access,
    pub helper_action: Option<HelperAction>,
    /// Problem with the last refresh. Goes away once a refresh succeeds.
    pub error: Option<String>,
    /// Outcome of a one-time operation. Stays until it is dismissed.
    pub notice: Option<String>,
}

impl Snapshot {
    pub fn hottest_c(&self) -> Option<f64> {
        self.sensors
            .iter()
            .map(|sensor| sensor.temp_c)
            .reduce(f64::max)
    }
}

enum Command {
    Refresh,
    RunHelperAction(HelperAction),
    HelperActionDone(Result<bool>),
    Shutdown(Sender<()>),
}

struct Shared {
    snapshot: Mutex<Snapshot>,
    commands: Sender<Command>,
    on_update: OnceLock<Box<dyn Fn() + Send + Sync>>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Snapshot> {
        // The state stays usable even if another thread panicked with the lock.
        self.snapshot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn notify(&self) {
        if let Some(on_update) = self.on_update.get() {
            on_update();
        }
    }
}

/// Handle to the control thread. Clones refer to the same engine.
#[derive(Clone)]
pub struct Engine {
    shared: Arc<Shared>,
}

impl Engine {
    pub fn start() -> Self {
        let (commands, receiver) = mpsc::channel();
        let (settings_path, settings, notice) = load_settings();
        let shared = Arc::new(Shared {
            snapshot: Mutex::new(Snapshot {
                settings: settings.clone(),
                notice,
                ..Default::default()
            }),
            commands,
            on_update: OnceLock::new(),
        });

        let worker = Worker {
            shared: Arc::clone(&shared),
            smc: None,
            hysteresis: Vec::new(),
            heat_meter: HeatMeter::default(),
            settings_path,
            saved_settings: settings,
            save_due: None,
            suspended: false,
        };
        thread::Builder::new()
            .name("fan-control".to_owned())
            .spawn(move || worker.run(&receiver))
            .expect("failed to start the fan control thread");

        Self { shared }
    }

    /// Registers a callback that runs on the control thread after every update.
    pub fn on_update(&self, callback: impl Fn() + Send + Sync + 'static) {
        let _ = self.shared.on_update.set(Box::new(callback));
    }

    pub fn snapshot(&self) -> Snapshot {
        self.shared.lock().clone()
    }

    /// Changes the settings. They are applied right away and saved shortly after.
    pub fn edit_settings(&self, edit: impl FnOnce(&mut AppSettings)) {
        edit(&mut self.shared.lock().settings);
        self.refresh();
    }

    pub fn dismiss_notice(&self) {
        self.shared.lock().notice = None;
    }

    pub fn refresh(&self) {
        let _ = self.shared.commands.send(Command::Refresh);
    }

    pub fn run_helper_action(&self, action: HelperAction) {
        let _ = self.shared.commands.send(Command::RunHelperAction(action));
    }

    /// Returns the fans to macOS, saves the settings and stops the engine.
    /// Safe to call more than once.
    pub fn shutdown(&self) {
        // Unlocking manual control can take the helper up to 10 seconds, and the
        // release has to wait for it.
        const TIMEOUT: Duration = Duration::from_secs(13);

        let (done, finished) = mpsc::channel();
        if self.shared.commands.send(Command::Shutdown(done)).is_ok() {
            let _ = finished.recv_timeout(TIMEOUT);
        }
    }
}

struct Worker {
    shared: Arc<Shared>,
    smc: Option<AppleSmc>,
    hysteresis: Vec<HysteresisState>,
    heat_meter: HeatMeter,
    settings_path: Option<PathBuf>,
    saved_settings: AppSettings,
    save_due: Option<Instant>,
    /// Set while the helper is being removed, so that the engine does not take
    /// the fans back in the meantime.
    suspended: bool,
}

impl Worker {
    fn run(mut self, commands: &Receiver<Command>) {
        match detect_system_info() {
            Ok(system) => {
                let mut snapshot = self.shared.lock();
                snapshot.profile = profile_for_model(&system.model_identifier);
                snapshot.system = Some(system);
            }
            Err(err) => self.notify_user(format!("This Mac could not be identified: {err:#}")),
        }

        loop {
            let error = self.tick().err().map(|err| format!("{err:#}"));
            self.report(error);

            if let Some(done) = self.wait_for_next_tick(commands) {
                self.release_fans();
                self.save_settings();
                let _ = done.send(());
                return;
            }
        }
    }

    fn notify_user(&self, notice: String) {
        self.shared.lock().notice = Some(notice);
        self.shared.notify();
    }

    fn report(&self, error: Option<String>) {
        self.shared.lock().error = error;
        self.shared.notify();
    }

    /// Handles commands until the next refresh is due. Returns the channel to
    /// confirm on when the engine should stop.
    fn wait_for_next_tick(&mut self, commands: &Receiver<Command>) -> Option<Sender<()>> {
        let interval = self.shared.lock().settings.refresh_interval_ms.clamp(
            *REFRESH_INTERVAL_RANGE_MS.start(),
            *REFRESH_INTERVAL_RANGE_MS.end(),
        );
        let tick_done = Instant::now();
        let mut next_tick = tick_done + Duration::from_millis(interval);

        loop {
            let wake_at = self.save_due.map_or(next_tick, |due| due.min(next_tick));
            let left = wake_at.saturating_duration_since(Instant::now());

            match commands.recv_timeout(left) {
                Ok(first) => {
                    for command in std::iter::once(first).chain(commands.try_iter()) {
                        match command {
                            Command::Refresh => {
                                next_tick = next_tick.min(tick_done + MIN_TICK_SPACING);
                            }
                            Command::RunHelperAction(action) => self.start_helper_action(action),
                            Command::HelperActionDone(result) => {
                                self.finish_helper_action(result);
                                next_tick = tick_done;
                            }
                            Command::Shutdown(done) => return Some(done),
                        }
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                // The app is gone without a shutdown.
                Err(RecvTimeoutError::Disconnected) => return Some(mpsc::channel().0),
            }

            if self.shared.lock().settings != self.saved_settings {
                self.save_due
                    .get_or_insert_with(|| Instant::now() + SAVE_DELAY);
            }
            if self.save_due.is_some_and(|due| due <= Instant::now()) {
                self.save_settings();
            }
            if Instant::now() >= next_tick {
                return None;
            }
        }
    }

    fn tick(&mut self) -> Result<()> {
        if self.smc.is_none() {
            self.smc = Some(AppleSmc::connect().context("AppleSMC is not available")?);
        }
        let smc = self.smc.as_ref().expect("connected above");
        let fans = match smc.read_all_fans() {
            Ok(fans) => fans,
            Err(err) => {
                // Reconnect on the next round.
                self.smc = None;
                return Err(err.context("Fan speeds could not be read"));
            }
        };

        let (settings, profile) = {
            let mut snapshot = self.shared.lock();
            snapshot.settings.sync_with_fans(fans.len());
            (snapshot.settings.clone(), snapshot.profile)
        };
        self.hysteresis
            .resize(fans.len(), HysteresisState::default());

        let sensors = profile.map_or_else(Vec::new, |profile| {
            read_sensor_snapshots_best_effort(smc, &resolve_profile_sensors(profile))
        });
        let hottest_c = sensors.iter().map(|sensor| sensor.temp_c).reduce(f64::max);

        let mut statuses = Vec::with_capacity(fans.len());
        let mut actions = Vec::with_capacity(fans.len());
        for ((info, fan), hysteresis) in fans
            .into_iter()
            .zip(&settings.fans)
            .zip(&mut self.hysteresis)
        {
            let followed = match &fan.mode {
                FanControlMode::Adaptive { target, .. } | FanControlMode::Curve { target, .. } => {
                    Some(read_target(smc, target, profile, &sensors))
                }
                _ => None,
            };
            let (temp_c, error) = match followed {
                Some(Ok(temp_c)) => (Some(temp_c), None),
                Some(Err(err)) => (None, Some(format!("{err:#}"))),
                None => (hottest_c, None),
            };
            let decision = policy::decide(&fan.mode, &info, temp_c, hysteresis);
            actions.push(decision.action);
            statuses.push(FanStatus {
                info,
                temp_c,
                requested_rpm: decision.requested_rpm,
                error,
            });
        }

        let heat_sources = self.heat_meter.sample();
        let (backend, access) = detect_access();
        {
            // Published before applying, which can take seconds the first time.
            let mut snapshot = self.shared.lock();
            snapshot.fans = statuses;
            snapshot.sensors = sensors;
            snapshot.heat_sources = heat_sources;
            snapshot.access = access;
        }
        self.shared.notify();

        if backend.can_write() && !self.suspended {
            backend
                .apply_plan(smc, &FanControlPlan::new(actions), Some(CONTROL_LEASE))
                .context("Fan speeds could not be changed")?;
        }
        Ok(())
    }

    fn release_fans(&self) {
        let Some(smc) = &self.smc else { return };
        let fan_count = self.shared.lock().fans.len();
        let backend = ControlBackend::detect();
        if fan_count == 0 || !backend.can_write() {
            return;
        }

        let plan = FanControlPlan::release(0..fan_count);
        if let Err(first) = backend.apply_plan(smc, &plan, None)
            && let Err(second) = backend.apply_plan(smc, &plan, None)
        {
            eprintln!("fans were not returned to macOS: {first:#}; retry: {second:#}");
        }
    }

    fn save_settings(&mut self) {
        self.save_due = None;
        let mut settings = self.shared.lock().settings.clone();
        if settings == self.saved_settings {
            return;
        }
        // Remembered even on failure. The next change tries again.
        self.saved_settings = settings.clone();
        let Some(path) = &self.settings_path else {
            return;
        };
        if let Err(err) = settings.save(path) {
            self.notify_user(format!("Settings could not be saved: {err:#}"));
        }
    }

    fn start_helper_action(&mut self, action: HelperAction) {
        {
            let mut snapshot = self.shared.lock();
            if snapshot.helper_action.is_some() {
                return;
            }
            snapshot.helper_action = Some(action);
        }
        self.shared.notify();

        if action == HelperAction::Uninstall {
            // Without the helper there is no way to release the fans.
            self.suspended = true;
            self.release_fans();
        }

        // The password prompt can stay open for minutes, and the fans have to be
        // steered meanwhile.
        let commands = self.shared.commands.clone();
        thread::spawn(move || {
            let _ = commands.send(Command::HelperActionDone(request_helper_action(action)));
        });
    }

    fn finish_helper_action(&mut self, result: Result<bool>) {
        self.suspended = false;
        let action = self.shared.lock().helper_action.take();
        if let Err(err) = result {
            let what = match action {
                Some(HelperAction::Uninstall) => "removed",
                _ => "installed",
            };
            self.notify_user(format!("The helper could not be {what}: {err:#}"));
        }
    }
}

fn load_settings() -> (Option<PathBuf>, AppSettings, Option<String>) {
    match AppSettings::settings_path() {
        Ok(path) => {
            let (settings, err) = AppSettings::load_or_default(&path);
            let notice = err.map(|err| {
                format!(
                    "Saved settings could not be read, so the defaults are in use. \
                     The old file is kept as settings.invalid.yaml. {err:#}"
                )
            });
            (Some(path), settings, notice)
        }
        Err(err) => (None, AppSettings::default(), Some(format!("{err:#}"))),
    }
}

fn detect_access() -> (ControlBackend, Access) {
    if is_root() {
        return (ControlBackend::DirectRoot, Access::Full);
    }
    let client = HelperClient::system();
    match client.ping() {
        Ok(status) => {
            let access = if status.version == env!("CARGO_PKG_VERSION") {
                Access::Full
            } else {
                Access::OutdatedHelper {
                    version: status.version,
                }
            };
            (ControlBackend::Helper(client), access)
        }
        Err(_) => (
            ControlBackend::Unavailable,
            Access::ReadOnly {
                helper_installed: helper_binary_path().exists(),
            },
        ),
    }
}

fn read_target(
    smc: &AppleSmc,
    target: &TargetSelector,
    profile: Option<&'static SensorProfile>,
    known: &[SensorSnapshot],
) -> Result<f64> {
    let wanted = resolve_target_sensors(target, profile)?;
    let (known_keys, unknown): (Vec<_>, Vec<_>) = wanted
        .into_iter()
        .partition(|sensor| known.iter().any(|snapshot| snapshot.key == sensor.key));
    let mut snapshots: Vec<_> = known
        .iter()
        .filter(|snapshot| known_keys.iter().any(|sensor| sensor.key == snapshot.key))
        .cloned()
        .collect();
    snapshots.extend(read_sensor_snapshots_best_effort(smc, &unknown));

    reduce_target_temperature(target, &snapshots)
        .context("The chosen sensor cannot be read, so macOS controls this fan")
}
