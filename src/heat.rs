//! Finds the apps that heat up the Mac.
//!
//! Command line tools, build jobs and helper processes are counted towards the
//! app that started them, because their own names rarely say where they come
//! from.
//!
//! macOS counts the energy the CPU spends on every process. Practically all of
//! it turns into heat, so watts are a direct measure of who warms up the
//! machine. Reading the counters of the user's own processes needs no special
//! rights. Processes of other users and of the system are not readable, and
//! energy used by the GPU is not part of the counter.

use std::{
    cell::RefCell,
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
pub const MIN_WATTS: f64 = 0.05;
pub const MAX_SOURCES: usize = 5;
pub const MAX_PROGRAMS: usize = 5;
/// Longer chains of parents do not occur in practice.
const MAX_DEPTH: usize = 32;
/// They only pass on the work of whoever runs them.
const SHELLS: [&str; 6] = ["bash", "fish", "login", "sh", "sudo", "zsh"];

/// An app with everything it started, or a tool that no app started.
#[derive(Debug, Clone, PartialEq)]
pub struct HeatSource {
    pub name: String,
    /// App bundle or executable, for the icon.
    pub path: PathBuf,
    /// Total power, including all programs.
    pub watts: f64,
    /// Power of the app without the programs it started.
    pub own_watts: f64,
    /// Programs the app started, the hottest first.
    pub programs: Vec<Program>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Program {
    pub name: String,
    pub watts: f64,
}

/// Power as short text, such as `4.8 W`.
pub fn format_power(watts: f64) -> String {
    let decimals = usize::from(watts < 9.95);
    format!("{watts:.decimals$} W")
}

/// What a process is counted towards.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Account {
    /// App bundle, or executable if no app started the process.
    source: PathBuf,
    /// `None` for processes of the source itself.
    program: Option<String>,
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
    accounts: HashMap<Account, f64>,
    primed: bool,
}

impl Ledger {
    /// Adds a sample. `since` is the time of the previous one on the clock of the
    /// process start times. `account` tells what a process counts towards.
    fn update(
        &mut self,
        readings: &[Reading],
        since: u64,
        elapsed: Duration,
        account: impl Fn(c_int) -> Option<Account>,
    ) {
        let mut joules: HashMap<Account, f64> = HashMap::new();
        for reading in readings {
            let before = match self.counters.get(&reading.id) {
                Some(before) => *before,
                // Compilers and the like often live only for a few seconds.
                None if reading.id.1 > since => 0,
                None => continue,
            };
            let spent = reading.energy_nj.saturating_sub(before);
            if spent > 0
                && let Some(account) = account(reading.id.0)
            {
                *joules.entry(account).or_default() += spent as f64 / 1e9;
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
        for account in joules.keys() {
            self.accounts.entry(account.clone()).or_default();
        }
        self.accounts.retain(|account, watts| {
            let now = joules.get(account).copied().unwrap_or_default() / seconds;
            *watts += (now - *watts) * weight;
            *watts >= MIN_WATTS / 10.0
        });
    }

    fn top(&self) -> Vec<HeatSource> {
        let mut sources: HashMap<&Path, HeatSource> = HashMap::new();
        for (account, watts) in &self.accounts {
            let source = sources
                .entry(&account.source)
                .or_insert_with(|| HeatSource {
                    name: display_name(&account.source),
                    path: account.source.clone(),
                    watts: 0.0,
                    own_watts: 0.0,
                    programs: Vec::new(),
                });
            source.watts += watts;
            match &account.program {
                None => source.own_watts += watts,
                Some(name) if *watts >= MIN_WATTS => source.programs.push(Program {
                    name: name.clone(),
                    watts: *watts,
                }),
                Some(_) => {}
            }
        }

        let mut sources: Vec<_> = sources
            .into_values()
            .filter(|source| source.watts >= MIN_WATTS)
            .collect();
        for source in &mut sources {
            source.programs.sort_by(|a, b| {
                b.watts
                    .total_cmp(&a.watts)
                    .then_with(|| a.name.cmp(&b.name))
            });
            source.programs.truncate(MAX_PROGRAMS);
        }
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
                let processes = ProcessTree::new(inspect);
                self.ledger
                    .update(&read_all(), since, now - last, |pid| processes.account(pid));
                self.last_sample = Some((now, clock));
            }
            Some(_) => {}
        }
        self.ledger.primed.then(|| self.ledger.top())
    }
}

struct Process {
    executable: PathBuf,
    /// The process that started this one, or that macOS holds responsible for it
    /// if the parent is gone.
    started_by: Option<c_int>,
}

#[derive(Clone)]
enum Origin {
    App(PathBuf),
    Tool(PathBuf),
}

/// Follows processes back to the app that started them.
struct ProcessTree<F> {
    inspect: F,
    /// Processes share most of their ancestors.
    origins: RefCell<HashMap<c_int, Option<Origin>>>,
}

impl<F: Fn(c_int) -> Option<Process>> ProcessTree<F> {
    fn new(inspect: F) -> Self {
        Self {
            inspect,
            origins: RefCell::default(),
        }
    }

    fn account(&self, pid: c_int) -> Option<Account> {
        let executable = (self.inspect)(pid)?.executable;
        let source = match self.origin(pid, 0) {
            Some(Origin::App(path) | Origin::Tool(path)) => path,
            // Nothing but shells up to the top.
            None => executable.clone(),
        };
        let program = (!executable.starts_with(&source)).then(|| program_name(&executable));
        Some(Account { source, program })
    }

    /// The topmost app above a process, or else the topmost tool.
    fn origin(&self, pid: c_int, depth: usize) -> Option<Origin> {
        if let Some(known) = self.origins.borrow().get(&pid) {
            return known.clone();
        }
        // Also ends circles, should two processes ever point at each other.
        self.origins.borrow_mut().insert(pid, None);

        let process = (self.inspect)(pid)?;
        let above = process
            .started_by
            .filter(|_| depth < MAX_DEPTH)
            .and_then(|parent| self.origin(parent, depth + 1));
        let origin = match (above, installed_app(&process.executable)) {
            (Some(Origin::App(app)), _) | (_, Some(app)) => Some(Origin::App(app)),
            (Some(tool), None) => Some(tool),
            (None, None) => {
                (!is_shell(&process.executable)).then(|| Origin::Tool(process.executable.clone()))
            }
        };
        self.origins.borrow_mut().insert(pid, origin.clone());
        origin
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

/// The app a user would recognize. Tools such as Python also come as bundles,
/// but not in one of the folders for applications.
fn installed_app(executable: &Path) -> Option<PathBuf> {
    app_bundle(executable).filter(|bundle| {
        bundle.starts_with("/System/Library/CoreServices")
            || bundle
                .components()
                .any(|component| component.as_os_str() == "Applications")
    })
}

fn is_shell(executable: &Path) -> bool {
    executable
        .file_name()
        .is_some_and(|name| SHELLS.iter().any(|shell| name == *shell))
}

fn program_name(executable: &Path) -> String {
    if let Some(app) = installed_app(executable) {
        return display_name(&app);
    }
    let name = display_name(executable);
    let is_service = executable.components().any(|component| {
        Path::new(component.as_os_str())
            .extension()
            .is_some_and(|extension| extension == "xpc" || extension == "appex")
    });
    if is_service {
        // com.apple.WebKit.WebContent
        return name.rsplit('.').next().unwrap_or(&name).to_owned();
    }
    // Cargo appends a hash to the names of test binaries.
    match name.rsplit_once('-') {
        Some((stem, hash))
            if hash.len() == 16 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()) =>
        {
            stem.to_owned()
        }
        _ => name,
    }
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

fn inspect(pid: c_int) -> Option<Process> {
    Some(Process {
        executable: executable_of(pid)?,
        started_by: parent_pid(pid)
            .or_else(|| responsible_pid(pid))
            .filter(|parent| *parent != pid),
    })
}

/// `struct proc_bsdshortinfo` from `<sys/proc_info.h>`.
#[repr(C)]
struct ProcBsdShortInfo {
    pid: u32,
    parent_pid: u32,
    rest: [u32; 14],
}

const PROC_PIDT_SHORTBSDINFO: c_int = 13;

/// The parent, unless that is launchd. launchd adopts every process whose parent
/// is gone, so it says nothing about the origin.
fn parent_pid(pid: c_int) -> Option<c_int> {
    let mut info = std::mem::MaybeUninit::<ProcBsdShortInfo>::zeroed();
    let size = size_of::<ProcBsdShortInfo>() as c_int;
    // SAFETY: the layout matches the requested flavor and the size is passed on.
    let info = unsafe {
        let written = libc::proc_pidinfo(
            pid,
            PROC_PIDT_SHORTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        );
        if written != size {
            return None;
        }
        info.assume_init()
    };
    c_int::try_from(info.parent_pid)
        .ok()
        .filter(|parent| *parent > 1)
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

    /// Processes below 10 belong to the browser itself, the others are compilers
    /// it started.
    fn account(pid: c_int) -> Option<Account> {
        Some(Account {
            source: PathBuf::from("/Applications/Browser.app"),
            program: (pid >= 10).then(|| "compiler".to_owned()),
        })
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
    fn adds_up_an_app_and_the_programs_it_started() {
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
            account,
        );

        let [browser] = &ledger.top()[..] else {
            panic!("expected one source");
        };
        assert_eq!(browser.name, "Browser");
        assert!((browser.watts - 3.0).abs() < 1e-6);
        assert!((browser.own_watts - 2.0).abs() < 1e-6);
        assert_eq!(browser.programs.len(), 1);
        assert_eq!(browser.programs[0].name, "compiler");
        assert!((browser.programs[0].watts - 1.0).abs() < 1e-6);
    }

    #[test]
    fn counts_new_processes_but_not_the_past_of_old_ones() {
        let mut ledger = ledger(&[]);
        // Started at 150, after the last sample at 100.
        ledger.update(&[reading(11, 150, 3.0)], 100, SECOND, account);
        assert!((ledger.top()[0].watts - 3.0).abs() < 1e-6);

        // Has been running since 50 and only just became readable.
        ledger.update(&[reading(1, 50, 9000.0)], 160, SECOND, account);
        assert!(ledger.top()[0].own_watts < 1e-6);
    }

    #[test]
    fn reused_process_numbers_do_not_mix() {
        let mut ledger = ledger(&[reading(1, 5, 100.0)]);
        ledger.update(&[reading(1, 150, 2.0)], 100, SECOND, account);
        assert!((ledger.top()[0].watts - 2.0).abs() < 1e-6);
    }

    #[test]
    fn short_spikes_are_smoothed_and_idle_apps_disappear() {
        let mut ledger = ledger(&[reading(1, 5, 0.0)]);
        ledger.update(&[reading(1, 5, 1.0)], 100, SECOND, account);
        ledger.update(&[reading(1, 5, 21.0)], 100, SECOND, account);
        let spike = ledger.top()[0].watts;
        assert!((1.0..5.0).contains(&spike), "spike shows as {spike} W");

        for _ in 0..90 {
            ledger.update(&[reading(1, 5, 21.0)], 100, SECOND, account);
        }
        assert!(ledger.top().is_empty());
        assert!(ledger.accounts.is_empty());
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
        assert_eq!(program_name(tool), "python3.12");
    }

    #[test]
    fn program_names_are_readable() {
        let name = |path: &str| program_name(Path::new(path));
        assert_eq!(
            name("/work/target/debug/deps/projector-3ef48d03b63d9ce2"),
            "projector"
        );
        assert_eq!(name("/usr/bin/clang-format"), "clang-format");
        assert_eq!(
            name(
                "/System/Library/WebKit.framework/XPCServices/com.apple.WebKit.WebContent.xpc/Contents/MacOS/com.apple.WebKit.WebContent"
            ),
            "WebContent"
        );
        assert_eq!(
            name("/Applications/Xcode.app/Contents/Developer/Agents/xctest"),
            "Xcode"
        );
    }

    /// Builds a tree from (process, started by, executable).
    fn tree(
        processes: &'static [(c_int, c_int, &'static str)],
    ) -> ProcessTree<impl Fn(c_int) -> Option<Process>> {
        ProcessTree::new(|pid| {
            processes
                .iter()
                .find(|(process, _, _)| *process == pid)
                .map(|(_, started_by, executable)| Process {
                    executable: PathBuf::from(executable),
                    started_by: (*started_by > 0).then_some(*started_by),
                })
        })
    }

    fn belongs(account: Option<Account>) -> (String, Option<String>) {
        let account = account.unwrap();
        (display_name(&account.source), account.program)
    }

    #[test]
    fn programs_count_towards_the_app_that_started_them() {
        let tree = tree(&[
            (10, 0, "/Applications/Claude.app/Contents/MacOS/Claude"),
            (
                11,
                10,
                "/Applications/Claude.app/Contents/Frameworks/Helper.app/Contents/MacOS/Helper",
            ),
            // A command line tool that comes as a bundle, but is not an app.
            (
                12,
                10,
                "/Users/me/Library/Application Support/Claude/claude.app/Contents/MacOS/claude",
            ),
            (13, 12, "/bin/zsh"),
            (14, 13, "/work/edit_final"),
        ]);

        let claude = "Claude".to_owned();
        assert_eq!(belongs(tree.account(10)), (claude.clone(), None));
        assert_eq!(belongs(tree.account(11)), (claude.clone(), None));
        assert_eq!(
            belongs(tree.account(12)),
            (claude.clone(), Some("claude".to_owned()))
        );
        assert_eq!(
            belongs(tree.account(14)),
            (claude, Some("edit_final".to_owned()))
        );
    }

    #[test]
    fn programs_without_an_app_count_towards_the_topmost_tool() {
        let tree = tree(&[
            (20, 0, "/opt/homebrew/bin/tmux"),
            (21, 20, "/bin/zsh"),
            (22, 21, "/usr/bin/make"),
            (30, 0, "/bin/bash"),
            (31, 30, "/usr/bin/backup"),
            (40, 0, "/bin/sh"),
        ]);

        assert_eq!(
            belongs(tree.account(22)),
            ("tmux".to_owned(), Some("make".to_owned()))
        );
        assert_eq!(belongs(tree.account(31)), ("backup".to_owned(), None));
        assert_eq!(belongs(tree.account(40)), ("sh".to_owned(), None));
    }

    #[test]
    fn circles_do_not_hang() {
        let tree = tree(&[(50, 51, "/usr/bin/a"), (51, 50, "/usr/bin/b")]);
        assert!(tree.account(50).is_some());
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

        let me = ProcessTree::new(inspect)
            .account(std::process::id() as c_int)
            .unwrap();
        let watts = meter.ledger.accounts.get(&me).copied().unwrap_or_default();
        assert!(watts > 0.1, "a busy core shows as {watts} W for {me:?}");
    }
}
