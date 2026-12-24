//! `subtle-native site-check`: does this machine meet the appliance's minimum requirements,
//! and does the service work on it, end to end, as a canary before patient data arrives?
//!
//! The hardware thresholds follow "Minimum requirements" and "Compute" in docs/hardware.org.

use std::collections::HashSet;
use std::fmt;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;

use native_core::Config;
use native_core::config::Destination;
use supspect::product::SupSpect;

use crate::ProductConfig;

/// Ubuntu 24.04 LTS or later for the CUDA build; the CPU build also runs on the old machines' Ubuntu 20.04.
const MIN_UBUNTU: (u32, u32) = if cfg!(feature = "cuda") { (24, 4) } else { (20, 4) };
/// At least 6 CPU cores.
const MIN_CORES: usize = 6;
/// 32 GB installed shows as about 31 GiB after firmware reservations.
const MIN_MEM_KIB: u64 = 30 * 1024 * 1024;
/// One NVMe of 1 TB; 1 TB drives hold about 1.0e12 bytes.
const MIN_NVME_BYTES: u64 = 990_000_000_000;
/// At least 16 GB of GPU memory; 16 GB cards report about 16,300 MiB.
const MIN_GPU_MIB: u64 = 15_000;
/// Ampere generation or later.
const MIN_COMPUTE_CAP: (u32, u32) = (8, 0);
/// The CUDA version the service is built with; the driver must support it.
const MIN_DRIVER_CUDA: (u32, u32) = (12, 8);
/// Free space below which the data directory is a warning.
const MIN_FREE_BYTES: u64 = 100_000_000_000;
/// Slices of the synthetic canary volume.
const CANARY_FRAMES: usize = 64;
/// Canary time on the CPU above which the CPU is a warning; 6 cores of a 2019 Xeon Silver take about 11 s.
const MAX_CPU_CANARY: std::time::Duration = std::time::Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Pass,
    Warn,
    Fail,
    Skip,
}

impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Status::Pass => "PASS",
            Status::Warn => "WARN",
            Status::Fail => "FAIL",
            Status::Skip => "SKIP",
        })
    }
}

#[derive(Debug, Clone)]
pub struct Check {
    pub group: &'static str,
    pub name: String,
    pub status: Status,
    pub detail: String,
}

fn check(group: &'static str, name: &str, status: Status, detail: impl Into<String>) -> Check {
    Check { group, name: name.into(), status, detail: detail.into() }
}

/// Runs a command and returns its standard output, or `None` when it is missing or fails.
pub type Runner = Box<dyn Fn(&str, &[&str]) -> Option<String>>;

/// The machine being checked: a file system root and a command runner, both replaceable in tests.
pub struct Host {
    pub root: PathBuf,
    pub run: Runner,
}

impl Host {
    pub fn real() -> Self {
        Host {
            root: PathBuf::from("/"),
            run: Box::new(|cmd, args| {
                let out = Command::new(cmd).args(args).output().ok()?;
                out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
            }),
        }
    }

    fn path(&self, p: &str) -> PathBuf {
        self.root.join(p.trim_start_matches('/'))
    }

    fn read(&self, p: &str) -> Option<String> {
        std::fs::read_to_string(self.path(p)).ok().map(|s| s.trim().to_string())
    }

    fn exists(&self, p: &str) -> bool {
        self.path(p).exists()
    }

    /// Entry names of a directory, sorted.
    fn list(&self, p: &str) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.path(p))
            .map(|d| d.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
            .unwrap_or_default();
        names.sort();
        names
    }
}

/// Every hardware and platform check from the minimum requirements; the GPU checks only when `needs_gpu`.
pub fn hardware(host: &Host, needs_gpu: bool) -> Vec<Check> {
    let mut out = vec![os(host, MIN_UBUNTU), cpu(host), memory(host), ecc_memory(host), nvme(host), igpu(host)];
    if needs_gpu {
        out.extend(gpu(host));
    } else {
        out.push(check(GPU, "NVIDIA GPU", Status::Skip, "not needed: every product runs on the CPU"));
    }
    out.extend([tpm(host), secure_boot(host)]);
    out.extend(ethernet(host));
    out
}

const PLATFORM: &str = "Platform";
const HW: &str = "Hardware";
const GPU: &str = "GPU";
const SECURITY: &str = "Security";
const NETWORK: &str = "Network";
const SERVICE: &str = "Service";

fn version_pair(s: &str) -> Option<(u32, u32)> {
    let mut it = s.trim().split('.');
    Some((it.next()?.parse().ok()?, it.next().unwrap_or("0").parse().ok()?))
}

fn os_release_value<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix('=')).map(|v| v.trim_matches('"'))
}

fn os(host: &Host, min: (u32, u32)) -> Check {
    let name = "Operating system";
    let Some(text) = host.read("/etc/os-release") else {
        return check(PLATFORM, name, Status::Fail, "cannot read /etc/os-release");
    };
    let pretty = os_release_value(&text, "PRETTY_NAME").unwrap_or("unknown").to_string();
    let is_ubuntu = os_release_value(&text, "ID") == Some("ubuntu");
    let version = os_release_value(&text, "VERSION_ID").and_then(version_pair);
    match version {
        Some(v) if is_ubuntu && v >= min => check(PLATFORM, name, Status::Pass, pretty),
        _ => {
            check(PLATFORM, name, Status::Fail, format!("{pretty}; Ubuntu {}.{:02} or later is required", min.0, min.1))
        }
    }
}

fn cpu(host: &Host) -> Check {
    let name = "CPU cores";
    let mut cores = HashSet::new();
    for cpu in host.list("/sys/devices/system/cpu") {
        if !(cpu.starts_with("cpu") && cpu[3..].chars().all(|c| c.is_ascii_digit()) && cpu.len() > 3) {
            continue;
        }
        let t = format!("/sys/devices/system/cpu/{cpu}/topology");
        if let (Some(pkg), Some(core)) =
            (host.read(&format!("{t}/physical_package_id")), host.read(&format!("{t}/core_id")))
        {
            cores.insert((pkg, core));
        }
    }
    let model = host
        .read("/proc/cpuinfo")
        .and_then(|t| {
            t.lines().find_map(|l| l.strip_prefix("model name")?.split_once(':').map(|(_, v)| v.trim().to_string()))
        })
        .unwrap_or_else(|| "unknown CPU".into());
    let n = cores.len();
    let status = if n >= MIN_CORES { Status::Pass } else { Status::Fail };
    check(HW, name, status, format!("{n} physical cores, {model}; at least {MIN_CORES} required"))
}

fn memory(host: &Host) -> Check {
    let name = "Memory";
    let kib = host.read("/proc/meminfo").and_then(|t| {
        t.lines().find_map(|l| l.strip_prefix("MemTotal:")?.trim().strip_suffix("kB")?.trim().parse::<u64>().ok())
    });
    match kib {
        Some(k) => {
            let gib = k as f64 / 1024.0 / 1024.0;
            let status = if k >= MIN_MEM_KIB { Status::Pass } else { Status::Fail };
            check(HW, name, status, format!("{gib:.1} GiB usable; 32 GB required"))
        }
        None => check(HW, name, Status::Fail, "cannot read /proc/meminfo"),
    }
}

fn ecc_memory(host: &Host) -> Check {
    let name = "ECC memory";
    if host.list("/sys/devices/system/edac/mc").iter().any(|m| m.starts_with("mc")) {
        check(HW, name, Status::Pass, "an ECC memory controller is active (EDAC)")
    } else {
        check(HW, name, Status::Warn, "no ECC memory controller found; confirm with: sudo dmidecode -t memory")
    }
}

fn nvme(host: &Host) -> Check {
    let name = "NVMe storage";
    let drives: Vec<(String, u64)> = host
        .list("/sys/block")
        .into_iter()
        .filter(|d| d.starts_with("nvme"))
        .filter_map(|d| {
            let sectors: u64 = host.read(&format!("/sys/block/{d}/size"))?.parse().ok()?;
            Some((d, sectors * 512))
        })
        .collect();
    let list = drives.iter().map(|(d, b)| format!("{d} {:.2} TB", *b as f64 / 1e12)).collect::<Vec<_>>().join(", ");
    if drives.iter().any(|(_, b)| *b >= MIN_NVME_BYTES) {
        check(HW, name, Status::Pass, list)
    } else if drives.is_empty() {
        check(HW, name, Status::Fail, "no NVMe drive; one M.2 NVMe of 1 TB is required")
    } else {
        check(HW, name, Status::Fail, format!("{list}; 1 TB is required"))
    }
}

struct Gpu {
    name: String,
    mib: u64,
    compute_cap: Option<(u32, u32)>,
    ecc: String,
}

fn parse_gpus(csv: &str) -> Vec<Gpu> {
    csv.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split(',').map(str::trim).collect();
            (f.len() >= 4).then(|| Gpu {
                name: f[0].to_string(),
                mib: f[1].parse().unwrap_or(0),
                compute_cap: version_pair(f[2]),
                ecc: f[3].to_string(),
            })
        })
        .collect()
}

fn driver_cuda_version(banner: &str) -> Option<(u32, u32)> {
    let rest = banner.split("CUDA Version:").nth(1)?;
    version_pair(rest.split_whitespace().next()?)
}

fn gpu(host: &Host) -> Vec<Check> {
    let query = ["--query-gpu=name,memory.total,compute_cap,ecc.mode.current", "--format=csv,noheader,nounits"];
    let gpus = (host.run)("nvidia-smi", &query).map(|s| parse_gpus(&s)).unwrap_or_default();
    let Some(g) = gpus.first() else {
        return vec![check(
            GPU,
            "NVIDIA GPU",
            Status::Fail,
            "no NVIDIA GPU found, or the NVIDIA driver is not installed (nvidia-smi failed)",
        )];
    };
    let which = if gpus.len() > 1 { format!(" (GPU 0 of {})", gpus.len()) } else { String::new() };
    let mut out = Vec::new();

    let consumer = g.name.contains("GeForce") || g.name.contains("TITAN");
    out.push(if consumer {
        check(
            GPU,
            "GPU model",
            Status::Fail,
            format!("{}{which}: a consumer card; a professional workstation card is required", g.name),
        )
    } else {
        check(GPU, "GPU model", Status::Pass, format!("{}{which}", g.name))
    });

    let status = if g.mib >= MIN_GPU_MIB { Status::Pass } else { Status::Fail };
    out.push(check(GPU, "GPU memory", status, format!("{} MiB; at least 16 GB required", g.mib)));

    out.push(match g.compute_cap {
        Some(cc) if cc >= MIN_COMPUTE_CAP => check(
            GPU,
            "GPU architecture",
            Status::Pass,
            format!("compute capability {}.{}, Ampere or later", cc.0, cc.1),
        ),
        Some(cc) => check(
            GPU,
            "GPU architecture",
            Status::Fail,
            format!("compute capability {}.{}; Ampere (8.0) or later required", cc.0, cc.1),
        ),
        None => check(GPU, "GPU architecture", Status::Fail, "unknown compute capability"),
    });

    out.push(match g.ecc.as_str() {
        "Enabled" => check(GPU, "GPU ECC", Status::Pass, "enabled"),
        "Disabled" => check(
            GPU,
            "GPU ECC",
            Status::Warn,
            "supported but disabled; enable with: sudo nvidia-smi -e 1, then reboot",
        ),
        other => {
            check(GPU, "GPU ECC", Status::Fail, format!("not supported ({other}); GPU memory with ECC is required"))
        }
    });

    let need = format!("{}.{}", MIN_DRIVER_CUDA.0, MIN_DRIVER_CUDA.1);
    out.push(match (host.run)("nvidia-smi", &[]).as_deref().and_then(driver_cuda_version) {
        Some(v) if v >= MIN_DRIVER_CUDA => {
            check(GPU, "NVIDIA driver", Status::Pass, format!("supports CUDA {}.{}; {need} needed", v.0, v.1))
        }
        Some(v) => check(
            GPU,
            "NVIDIA driver",
            Status::Fail,
            format!("supports CUDA {}.{}; update it to support CUDA {need}", v.0, v.1),
        ),
        None => check(GPU, "NVIDIA driver", Status::Fail, "cannot read the driver's CUDA version from nvidia-smi"),
    });
    out
}

fn igpu(host: &Host) -> Check {
    let name = "Integrated graphics";
    let mut displays = Vec::new();
    for dev in host.list("/sys/bus/pci/devices") {
        let base = format!("/sys/bus/pci/devices/{dev}");
        if host.read(&format!("{base}/class")).is_some_and(|c| c.starts_with("0x03")) {
            displays.push(host.read(&format!("{base}/vendor")).unwrap_or_default());
        }
    }
    let vendor = |v: &str| match v {
        "0x8086" => "Intel",
        "0x1002" => "AMD",
        "0x1a03" => "ASPEED (server management controller)",
        _ => "other",
    };
    if let Some(v) = displays.iter().find(|v| *v == "0x8086" || *v == "0x1002") {
        check(HW, name, Status::Pass, format!("{} display controller", vendor(v)))
    } else if let Some(v) = displays.iter().find(|v| *v != "0x10de") {
        check(HW, name, Status::Warn, format!("display controller from {}, but no CPU integrated graphics", vendor(v)))
    } else {
        check(
            HW,
            name,
            Status::Fail,
            "no display controller besides the NVIDIA GPU; a CPU with integrated graphics is required",
        )
    }
}

fn tpm(host: &Host) -> Check {
    let name = "TPM 2.0";
    let major = host.read("/sys/class/tpm/tpm0/tpm_version_major");
    if major.as_deref() == Some("2") || host.exists("/dev/tpmrm0") {
        check(SECURITY, name, Status::Pass, "TPM 2.0 present and enabled")
    } else if let Some(m) = major {
        check(SECURITY, name, Status::Fail, format!("TPM version {m}; TPM 2.0 is required"))
    } else {
        check(
            SECURITY,
            name,
            Status::Fail,
            "no TPM found; enable it in firmware setup (Intel PTT, AMD fTPM or a discrete TPM)",
        )
    }
}

const SECURE_BOOT_VAR: &str = "/sys/firmware/efi/efivars/SecureBoot-8be4df61-93ca-11d2-aa0d-00e098032b8c";

fn secure_boot(host: &Host) -> Check {
    let name = "Secure Boot";
    if !host.exists("/sys/firmware/efi") {
        return check(SECURITY, name, Status::Fail, "not booted in UEFI mode; UEFI with Secure Boot is required");
    }
    // An EFI variable is 4 bytes of attributes, then the value.
    match std::fs::read(host.path(SECURE_BOOT_VAR)).ok().and_then(|b| b.get(4).copied()) {
        Some(1) => check(SECURITY, name, Status::Pass, "enabled"),
        Some(_) => check(SECURITY, name, Status::Fail, "disabled; enable it in firmware setup"),
        None => check(SECURITY, name, Status::Fail, "state unknown; enable Secure Boot in firmware setup"),
    }
}

fn ethernet(host: &Host) -> Vec<Check> {
    let mut ports = Vec::new();
    for nic in host.list("/sys/class/net") {
        let base = format!("/sys/class/net/{nic}");
        let physical = host.exists(&format!("{base}/device")) && !host.exists(&format!("{base}/wireless"));
        if physical && host.read(&format!("{base}/type")).as_deref() == Some("1") {
            let up = host.read(&format!("{base}/operstate")).as_deref() == Some("up");
            let speed =
                host.read(&format!("{base}/speed")).and_then(|s| s.parse::<i64>().ok()).filter(|s| up && *s > 0);
            ports.push((nic, speed));
        }
    }
    let list = ports
        .iter()
        .map(|(n, s)| match s {
            Some(mbps) => format!("{n} {mbps} Mb/s"),
            None => format!("{n} no link"),
        })
        .collect::<Vec<_>>()
        .join(", ");
    let count = if ports.len() >= 2 {
        check(NETWORK, "Ethernet ports", Status::Pass, list.clone())
    } else {
        check(NETWORK, "Ethernet ports", Status::Fail, format!("{} port(s): {list}; 2 required", ports.len()))
    };
    let fastest = ports.iter().filter_map(|(_, s)| *s).max();
    let speed = match fastest {
        Some(s) if s >= 2500 => check(NETWORK, "Clinical link speed", Status::Pass, format!("fastest link {s} Mb/s")),
        Some(s) if s >= 1000 => check(
            NETWORK,
            "Clinical link speed",
            Status::Warn,
            format!("fastest link {s} Mb/s; 2.5 GbE or faster is preferred, and the switch port limits it too"),
        ),
        Some(s) => check(
            NETWORK,
            "Clinical link speed",
            Status::Fail,
            format!("fastest link {s} Mb/s; at least 1 GbE required"),
        ),
        None => check(
            NETWORK,
            "Clinical link speed",
            Status::Warn,
            "no port has a link; connect the clinical network and run again",
        ),
    };
    vec![count, speed]
}

/// The service on this machine: its configuration, data directory, DICOM port, destinations and a canary job.
pub fn service(config: &Config, products: &[ProductConfig], skip_inference: bool, host: &Host) -> Vec<Check> {
    let mut out = vec![check(SERVICE, "Configuration", Status::Pass, "valid")];
    out.push(data_dir(&config.node.data_dir, host));
    out.push(port(config));
    for d in &config.destinations {
        out.push(match native_core::scu::echo(&config.node.ae_title, d) {
            Ok(()) => check(
                SERVICE,
                &format!("Destination {}", d.name),
                Status::Pass,
                format!("{} at {}:{} answers C-ECHO", d.ae_title, d.host, d.port),
            ),
            Err(e) => check(SERVICE, &format!("Destination {}", d.name), Status::Fail, format!("{e:#}")),
        });
    }
    for p in products {
        out.push(match p {
            ProductConfig::SupSpect(_) if skip_inference => {
                check(SERVICE, "SupSPECT canary", Status::Skip, "skipped by --skip-inference")
            }
            ProductConfig::SupSpect(c) => supspect_canary(c, config),
        });
    }
    out
}

fn data_dir(dir: &Path, host: &Host) -> Check {
    let name = "Data directory";
    let probe = dir.join(".site-check");
    let writable = std::fs::create_dir_all(dir)
        .and_then(|_| std::fs::write(&probe, b"ok"))
        .and_then(|_| std::fs::remove_file(&probe));
    if let Err(e) = writable {
        return check(
            SERVICE,
            name,
            Status::Fail,
            format!("{} is not writable: {e}; run the check as the service user", dir.display()),
        );
    }
    let dir_s = dir.to_string_lossy();
    let free =
        (host.run)("df", &["-B1", "--output=avail", &dir_s]).and_then(|s| s.lines().last()?.trim().parse::<u64>().ok());
    match free {
        Some(b) if b >= MIN_FREE_BYTES => {
            check(SERVICE, name, Status::Pass, format!("{} writable, {:.0} GB free", dir.display(), b as f64 / 1e9))
        }
        Some(b) => {
            check(SERVICE, name, Status::Warn, format!("{} has only {:.0} GB free", dir.display(), b as f64 / 1e9))
        }
        None => check(SERVICE, name, Status::Warn, format!("{} writable; free space unknown", dir.display())),
    }
}

fn port(config: &Config) -> Check {
    let name = "DICOM port";
    let node = &config.node;
    match TcpListener::bind((node.bind.as_str(), node.port)) {
        Ok(_) => check(SERVICE, name, Status::Pass, format!("{}:{} is free for the service", node.bind, node.port)),
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
            let host = if node.bind == "0.0.0.0" { "127.0.0.1".to_string() } else { node.bind.clone() };
            let me =
                Destination { name: "this service".into(), ae_title: node.ae_title.clone(), host, port: node.port };
            match native_core::scu::echo("SITECHECK", &me) {
                Ok(()) => check(
                    SERVICE,
                    name,
                    Status::Pass,
                    format!("the service is running on port {} and answers C-ECHO", node.port),
                ),
                Err(_) => check(SERVICE, name, Status::Fail, format!("port {} is used by another program", node.port)),
            }
        }
        Err(e) => check(SERVICE, name, Status::Fail, format!("cannot listen on {}:{}: {e}", node.bind, node.port)),
    }
}

fn supspect_canary(c: &supspect::product::SupSpectConfig, config: &Config) -> Check {
    let name = "SupSPECT canary";
    let product = match SupSpect::new(c, &config.output) {
        Ok(p) => p,
        Err(e) => return check(SERVICE, name, Status::Fail, format!("cannot load the model: {e:#}")),
    };
    match product.canary(CANARY_FRAMES) {
        Ok(t) if product.device().is_cuda() => check(
            SERVICE,
            name,
            Status::Pass,
            format!("{CANARY_FRAMES} slices of 128x128 enhanced in {t:.2?} on the GPU"),
        ),
        Ok(t) => {
            let detail = format!("{CANARY_FRAMES} slices of 128x128 enhanced in {t:.2?} on the CPU");
            match product.fallback() {
                Some(why) => check(SERVICE, name, Status::Warn, format!("{detail}: {why}")),
                None if t <= MAX_CPU_CANARY => check(SERVICE, name, Status::Pass, detail),
                None => check(SERVICE, name, Status::Warn, format!("{detail}; at most {MAX_CPU_CANARY:?} expected")),
            }
        }
        Err(e) => check(SERVICE, name, Status::Fail, format!("{e:#}")),
    }
}

/// Print the checks grouped as they were made, then a summary line; returns whether none failed.
pub fn report(checks: &[Check]) -> bool {
    let mut group = "";
    for c in checks {
        if c.group != group {
            group = c.group;
            println!("\n{group}");
        }
        println!("  {}  {:<22} {}", c.status, c.name, c.detail);
    }
    let count = |s| checks.iter().filter(|c| c.status == s).count();
    let failed = count(Status::Fail);
    println!(
        "\n{failed} failed, {} warnings, {} passed, {} skipped",
        count(Status::Warn),
        count(Status::Pass),
        count(Status::Skip)
    );
    failed == 0
}

#[cfg(test)]
#[path = "../../../test/unit/subtle-native/sitecheck.rs"]
mod tests;
