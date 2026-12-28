//! Finds the apps that heat up the Mac.
//!
//! macOS counts the energy the CPU spends on every process. Practically all of
//! it turns into heat, so watts are a direct measure of who warms up the
//! machine. Reading the counters of the user's own processes needs no special
//! rights. Processes of other users and of the system are not readable, and
//! energy used by the GPU is not part of the counter.

use std::{
    collections::HashMap,
    ffi::{CStr, c_int, c_void},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::OnceLock,
    time::{Duration, Instant},
};

/// Shorter intervals say little, because short bursts dominate them.
const MIN_INTERVAL: Duration = Duration::from_secs(1);
/// Time over which readings are averaged, so that the list does not jump around.
const SMOOTHING_SECS: f64 = 10.0;
/// Below this an app does not matter for the temperature.
const MIN_WATTS: f64 = 0.05;
pub const MAX_SOURCES: usize = 5;

/// An app or command line tool with all of its processes.
#[derive(Debug, Clone, PartialEq)]
pub struct HeatSource {
    pub name: String,
    /// App bundle or executable, for the icon.
    pub path: PathBuf,
    pub watts: f64,
}

impl HeatSource {
    /// Power as short text, such as `4.8 W`.
    pub fn power(&self) -> String {
        let decimals = usize::from(self.watts < 9.95);
        format!("{:.decimals$} W", self.watts)
    }
}

/// Identifies a process. The start time tells apart processes that got the same
/// number one after the other.
type ProcessId = (c_int, u64);

struct Reading {
    id: ProcessId,
    energy_nj: u64,
}

#[derive(Default)]
struct Ledger {
    /// Energy counters at the last sample.
    counters: HashMap<ProcessId, u64>,
    sources: HashMap<PathBuf, f64>,
    primed: bool,
}

impl Ledger {
    /// Adds a sample. `since` is the time of the previous one on the clock of the
    /// process start times. `owner` names what a process belongs to.
    fn update(
        &mut self,
        readings: &[Reading],
        since: u64,
        elapsed: Duration,
        owner: impl Fn(c_int) -> Option<PathBuf>,
    ) {
        let mut joules: HashMap<PathBuf, f64> = HashMap::new();
        for reading in readings {
            let before = match self.counters.get(&reading.id) {
                Some(before) => *before,
                // Compilers and the like often live only for a few seconds.
                None if reading.id.1 > since => 0,
                None => continue,
            };
            let spent = reading.energy_nj.saturating_sub(before);
            if spent > 0
                && let Some(owner) = owner(reading.id.0)
            {
                *joules.entry(owner).or_default() += spent as f64 / 1e9;
            }
        }
        self.counters = readings
            .iter()
            .map(|reading| (reading.id, reading.energy_nj))
            .collect();

        let seconds = elapsed.as_secs_f64();
        // The first sample has nothing to compare with, the second is the first
        // real measurement and counts in full.
        let weight = if self.primed {
            1.0 - (-seconds / SMOOTHING_SECS).exp()
        } else {
            1.0
        };
        self.primed = true;
        for path in joules.keys() {
            self.sources.entry(path.clone()).or_default();
        }
        self.sources.retain(|path, watts| {
            let now = joules.get(path).copied().unwrap_or_default() / seconds;
            *watts += (now - *watts) * weight;
            *watts >= MIN_WATTS / 10.0
        });
    }

    fn top(&self) -> Vec<HeatSource> {
        let mut sources: Vec<_> = self
            .sources
            .iter()
            .filter(|(_, watts)| **watts >= MIN_WATTS)
            .map(|(path, watts)| HeatSource {
                name: display_name(path),
                path: path.clone(),
                watts: *watts,
            })
            .collect();
        sources.sort_by(|a, b| {
            b.watts
                .total_cmp(&a.watts)
                .then_with(|| a.name.cmp(&b.name))
        });
        sources.truncate(MAX_SOURCES);
        sources
    }
}

#[derive(Default)]
pub struct HeatMeter {
    ledger: Ledger,
    last_sample: Option<(Instant, u64)>,
}

impl HeatMeter {
    /// Takes a sample and returns the hottest sources first. Calls in quick
    /// succession return the previous result. The first call returns `None`,
    /// because power is the difference between two samples.
    pub fn sample(&mut self) -> Option<Vec<HeatSource>> {
        let now = Instant::now();
        // SAFETY: reads a clock.
        let clock = unsafe { mach_absolute_time() };
        match self.last_sample {
            None => {
                self.ledger.counters = read_all()
                    .into_iter()
                    .map(|reading| (reading.id, reading.energy_nj))
                    .collect();
                self.last_sample = Some((now, clock));
            }
            Some((last, since)) if now - last >= MIN_INTERVAL => {
                self.ledger.update(&read_all(), since, now - last, owner_of);
                self.last_sample = Some((now, clock));
            }
            Some(_) => {}
        }
        self.ledger.primed.then(|| self.ledger.top())
    }
}

/// Outermost app bundle in a path. Helpers of browsers and similar apps sit in
/// bundles of their own inside of the main one.
fn app_bundle(executable: &Path) -> Option<PathBuf> {
    let mut bundle = PathBuf::new();
    for component in executable.components() {
        bundle.push(component);
        if bundle
            .extension()
            .is_some_and(|extension| extension == "app")
        {
            return Some(bundle);
        }
    }
    None
}

/// Whether a program is a part of macOS that works on behalf of an app, such as
/// the processes that draw web pages for Safari.
fn is_service(executable: &Path) -> bool {
    executable.components().any(|component| {
        let name = Path::new(component.as_os_str());
        name.extension()
            .is_some_and(|extension| extension == "xpc" || extension == "appex")
    })
}

fn owner_of(pid: c_int) -> Option<PathBuf> {
    let executable = executable_of(pid)?;
    if let Some(app) = app_bundle(&executable) {
        return Some(app);
    }
    if is_service(&executable)
        && let Some(app) = responsible_pid(pid)
            .and_then(executable_of)
            .and_then(|executable| app_bundle(&executable))
    {
        return Some(app);
    }
    Some(executable)
}

fn display_name(path: &Path) -> String {
    let name = if path.extension().is_some_and(|extension| extension == "app") {
        path.file_stem()
    } else {
        path.file_name()
    };
    name.unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

/// `struct rusage_info_v6` from `<sys/resource.h>`, as far as it is needed.
#[repr(C)]
struct RusageInfoV6 {
    uuid: [u8; 16],
    before_start: [u64; 8],
    proc_start_abstime: u64,
    before_energy: [u64; 31],
    energy_nj: u64,
    rest: [u64; 15],
}

const RUSAGE_INFO_V6: c_int = 6;
// The kernel writes the whole structure, so the size has to match exactly.
const _: () = assert!(size_of::<RusageInfoV6>() == 464);
const _: () = assert!(std::mem::offset_of!(RusageInfoV6, proc_start_abstime) == 80);
const _: () = assert!(std::mem::offset_of!(RusageInfoV6, energy_nj) == 336);

unsafe extern "C" {
    fn mach_absolute_time() -> u64;
    fn proc_pid_rusage(pid: c_int, flavor: c_int, buffer: *mut c_void) -> c_int;
}

fn read_all() -> Vec<Reading> {
    let mut pids = vec![0 as c_int; 8192];
    // SAFETY: the buffer is as large as announced.
    let count = unsafe {
        libc::proc_listallpids(
            pids.as_mut_ptr().cast(),
            (pids.len() * size_of::<c_int>()) as c_int,
        )
    };
    pids.truncate(usize::try_from(count).unwrap_or_default());

    pids.into_iter()
        .filter_map(|pid| {
            let mut info = std::mem::MaybeUninit::<RusageInfoV6>::zeroed();
            // SAFETY: the layout matches the requested flavor. The call fails for
            // processes that are gone or belong to someone else.
            let info = unsafe {
                if proc_pid_rusage(pid, RUSAGE_INFO_V6, info.as_mut_ptr().cast()) != 0 {
                    return None;
                }
                info.assume_init()
            };
            Some(Reading {
                id: (pid, info.proc_start_abstime),
                energy_nj: info.energy_nj,
            })
        })
        .collect()
}

fn executable_of(pid: c_int) -> Option<PathBuf> {
    let mut buffer = [0_u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: the buffer is as large as announced.
    let length =
        unsafe { libc::proc_pidpath(pid, buffer.as_mut_ptr().cast(), buffer.len() as u32) };
    let length = usize::try_from(length).ok().filter(|length| *length > 0)?;
    Some(PathBuf::from(std::ffi::OsStr::from_bytes(
        &buffer[..length],
    )))
}

/// The process that macOS holds responsible for another one. Activity Monitor
/// groups processes the same way. The function is not in the public headers, so
/// it is looked up at runtime and may be missing.
fn responsible_pid(pid: c_int) -> Option<c_int> {
    type Lookup = unsafe extern "C" fn(c_int) -> c_int;
    static LOOKUP: OnceLock<Option<Lookup>> = OnceLock::new();
    const NAME: &CStr = c"responsibility_get_pid_responsible_for_pid";

    let lookup = (*LOOKUP.get_or_init(|| {
        // SAFETY: the function has had this signature since macOS 10.14.
        unsafe {
            let symbol = libc::dlsym(libc::RTLD_DEFAULT, NAME.as_ptr());
            (!symbol.is_null()).then(|| std::mem::transmute::<*mut c_void, Lookup>(symbol))
        }
    }))?;
    // SAFETY: takes any process number and returns a negative one on failure.
    let responsible = unsafe { lookup(pid) };
    (responsible > 0).then_some(responsible)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: Duration = Duration::from_secs(1);

    fn reading(pid: c_int, start: u64, joules: f64) -> Reading {
        Reading {
            id: (pid, start),
            energy_nj: (joules * 1e9) as u64,
        }
    }

    /// Processes below 10 belong to one app, the others to another.
    fn owner(pid: c_int) -> Option<PathBuf> {
        Some(PathBuf::from(if pid < 10 {
            "/Applications/Browser.app"
        } else {
            "/usr/bin/compiler"
        }))
    }

    fn ledger(readings: &[Reading]) -> Ledger {
        Ledger {
            counters: readings
                .iter()
                .map(|reading| (reading.id, reading.energy_nj))
                .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn adds_up_all_processes_of_an_app() {
        let mut ledger = ledger(&[
            reading(1, 5, 100.0),
            reading(2, 5, 50.0),
            reading(11, 5, 7.0),
        ]);
        ledger.update(
            &[
                reading(1, 5, 103.0),
                reading(2, 5, 51.0),
                reading(11, 5, 9.0),
            ],
            100,
            SECOND * 2,
            owner,
        );

        let top = ledger.top();
        assert_eq!(top[0].name, "Browser");
        assert!((top[0].watts - 2.0).abs() < 1e-6);
        assert_eq!(top[1].name, "compiler");
        assert!((top[1].watts - 1.0).abs() < 1e-6);
    }

    #[test]
    fn counts_new_processes_but_not_the_past_of_old_ones() {
        let mut ledger = ledger(&[]);
        // Started at 150, after the last sample at 100.
        ledger.update(&[reading(11, 150, 3.0)], 100, SECOND, owner);
        assert!((ledger.top()[0].watts - 3.0).abs() < 1e-6);

        // Has been running since 50 and only just became readable.
        ledger.update(&[reading(1, 50, 9000.0)], 160, SECOND, owner);
        assert!(ledger.top().iter().all(|source| source.name != "Browser"));
    }

    #[test]
    fn reused_process_numbers_do_not_mix() {
        let mut ledger = ledger(&[reading(1, 5, 100.0)]);
        ledger.update(&[reading(1, 150, 2.0)], 100, SECOND, owner);
        assert!((ledger.top()[0].watts - 2.0).abs() < 1e-6);
    }

    #[test]
    fn short_spikes_are_smoothed_and_idle_apps_disappear() {
        let mut ledger = ledger(&[reading(1, 5, 0.0)]);
        ledger.update(&[reading(1, 5, 1.0)], 100, SECOND, owner);
        ledger.update(&[reading(1, 5, 21.0)], 100, SECOND, owner);
        let spike = ledger.top()[0].watts;
        assert!((1.0..5.0).contains(&spike), "spike shows as {spike} W");

        for _ in 0..90 {
            ledger.update(&[reading(1, 5, 21.0)], 100, SECOND, owner);
        }
        assert!(ledger.top().is_empty());
        assert!(ledger.sources.is_empty());
    }

    #[test]
    fn helpers_belong_to_the_outermost_app() {
        let helper = Path::new(
            "/Applications/Google Chrome.app/Contents/Frameworks/Helpers/Google Chrome Helper.app/Contents/MacOS/Google Chrome Helper",
        );
        let app = app_bundle(helper).unwrap();
        assert_eq!(app, Path::new("/Applications/Google Chrome.app"));
        assert_eq!(display_name(&app), "Google Chrome");

        let tool = Path::new("/usr/local/bin/python3.12");
        assert_eq!(app_bundle(tool), None);
        assert_eq!(display_name(tool), "python3.12");
        assert!(!is_service(tool));
        assert!(is_service(Path::new(
            "/System/Library/WebKit.framework/XPCServices/com.apple.WebKit.WebContent.xpc/Contents/MacOS/com.apple.WebKit.WebContent"
        )));
    }

    #[test]
    fn a_busy_process_shows_up_in_a_real_measurement() {
        let mut meter = HeatMeter::default();
        assert_eq!(meter.sample(), None);

        let end = Instant::now() + MIN_INTERVAL + Duration::from_millis(200);
        let mut value = 1.0_f64;
        while Instant::now() < end {
            value = std::hint::black_box(value.sin() + 1.0);
        }
        assert!(meter.sample().is_some());

        let me = std::env::current_exe().unwrap().canonicalize().unwrap();
        let watts = meter.ledger.sources.get(&me).copied().unwrap_or_default();
        assert!(watts > 0.1, "a busy core shows as {watts} W");
    }
}
