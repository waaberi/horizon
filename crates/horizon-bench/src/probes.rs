//! CPU, RAM and OS detection for benchmark reports. The program that
//! rendered the frames supplies the GPU and display.
use super::Hardware;
#[cfg(any(target_os = "macos", target_os = "linux"))]
use horizon_system::command_output as output;

impl Hardware {
    pub fn detect() -> Hardware {
        let probes = probes();
        Hardware {
            os: std::env::consts::OS.to_owned(),
            os_version: os_version(),
            arch: std::env::consts::ARCH.to_owned(),
            cpu: horizon_system::cpu(),
            cpu_threads: std::thread::available_parallelism().ok().map(|n| n.get()),
            cpu_cores: probes.cores,
            cpu_base_mhz: probes.base,
            cpu_boost_mhz: probes.boost,
            ram_mb: horizon_system::ram_bytes().map(|b| b >> 20),
            storage: None,
            form: probes.form,
            gpu: None,
            display: None,
        }
    }

    /// [`Hardware::detect`] with the kind of drive `game_dir` is on.
    pub fn detect_in(game_dir: &std::path::Path) -> Hardware {
        Hardware {
            storage: horizon_system::storage(game_dir).map(str::to_owned),
            ..Hardware::detect()
        }
    }
}

/// What `horizon_system::Machine` reads.
struct Probes {
    cores: Option<u16>,
    base: Option<u32>,
    boost: Option<u32>,
    form: Option<String>,
}

fn probes() -> Probes {
    let s = horizon_system::Machine::detect();
    let some = |n: u32| (n > 0).then_some(n);
    Probes {
        cores: (s.cores > 0).then_some(s.cores),
        base: some(s.cpu_base_mhz),
        boost: some(s.cpu_boost_mhz),
        form: (!s.form.is_empty()).then(|| s.form.to_owned()),
    }
}

/// `ac` or `battery`; `None` where it can't be read (and on machines without a battery on Linux).
pub fn power_source() -> Option<&'static str> {
    horizon_system::power()
}

#[cfg(target_os = "macos")]
fn os_version() -> Option<String> {
    output("sw_vers", &["-productVersion"])
}

#[cfg(target_os = "linux")]
fn os_version() -> Option<String> {
    let release = std::fs::read_to_string("/etc/os-release").ok()?;
    let name = key_value(&release, "PRETTY_NAME", '=')?
        .trim_matches('"')
        .to_owned();
    Some(match output("uname", &["-r"]) {
        Some(kernel) => format!("{name} (kernel {kernel})"),
        None => name,
    })
}

#[cfg(target_os = "linux")]
fn key_value<'a>(text: &'a str, key: &str, sep: char) -> Option<&'a str> {
    text.lines().find_map(|line| {
        let (k, v) = line.split_once(sep)?;
        (k.trim() == key).then(|| v.trim())
    })
}

#[cfg(target_os = "windows")]
fn os_version() -> Option<String> {
    horizon_system::windows_version()
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
fn os_version() -> Option<String> {
    None
}
