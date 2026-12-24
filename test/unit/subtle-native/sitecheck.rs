use super::*;

/// Write `files` under a temporary root, standing in for /etc, /proc, /sys and /dev.
fn tree(files: &[(&str, &[u8])]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (path, content) in files {
        let p = dir.path().join(path.trim_start_matches('/'));
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, content).unwrap();
    }
    dir
}

const A4000: &str = "NVIDIA RTX A4000, 16376, 8.6, Enabled\n";
const BANNER: &str = "| NVIDIA-SMI 590.48.01   Driver Version: 590.48.01   CUDA Version: 13.1 |";

fn host(root: &Path, gpus: Option<&'static str>, banner: &'static str) -> Host {
    Host {
        root: root.to_path_buf(),
        run: Box::new(move |cmd, args| match (cmd, args.is_empty()) {
            ("nvidia-smi", false) => gpus.map(String::from),
            ("nvidia-smi", true) => gpus.map(|_| banner.to_string()),
            _ => None,
        }),
    }
}

/// A machine that meets every minimum.
fn compliant() -> tempfile::TempDir {
    let mut files: Vec<(String, Vec<u8>)> = vec![
        ("/etc/os-release".into(), b"PRETTY_NAME=\"Ubuntu 24.04.3 LTS\"\nID=ubuntu\nVERSION_ID=\"24.04\"\n".to_vec()),
        ("/proc/meminfo".into(), b"MemTotal:       32617104 kB\n".to_vec()),
        ("/proc/cpuinfo".into(), b"model name\t: Intel(R) Core(TM) i7-14700\n".to_vec()),
        ("/sys/devices/system/edac/mc/mc0/size_mb".into(), b"32768".to_vec()),
        ("/sys/block/nvme0n1/size".into(), b"1953525168".to_vec()),
        ("/sys/bus/pci/devices/0000:00:02.0/class".into(), b"0x030000".to_vec()),
        ("/sys/bus/pci/devices/0000:00:02.0/vendor".into(), b"0x8086".to_vec()),
        ("/sys/bus/pci/devices/0000:01:00.0/class".into(), b"0x030000".to_vec()),
        ("/sys/bus/pci/devices/0000:01:00.0/vendor".into(), b"0x10de".to_vec()),
        ("/sys/class/tpm/tpm0/tpm_version_major".into(), b"2".to_vec()),
        (SECURE_BOOT_VAR.into(), vec![6, 0, 0, 0, 1]),
    ];
    for i in 0..8 {
        let t = format!("/sys/devices/system/cpu/cpu{i}/topology");
        files.push((format!("{t}/physical_package_id"), b"0".to_vec()));
        files.push((format!("{t}/core_id"), i.to_string().into_bytes()));
    }
    for (nic, speed) in [("enp1s0", "2500"), ("enp2s0", "1000")] {
        let n = format!("/sys/class/net/{nic}");
        files.push((format!("{n}/device/vendor"), b"0x8086".to_vec()));
        files.push((format!("{n}/type"), b"1".to_vec()));
        files.push((format!("{n}/operstate"), b"up".to_vec()));
        files.push((format!("{n}/speed"), speed.as_bytes().to_vec()));
    }
    // A bridge is not a physical port.
    files.push(("/sys/class/net/docker0/type".into(), b"1".to_vec()));
    let refs: Vec<(&str, &[u8])> = files.iter().map(|(p, c)| (p.as_str(), c.as_slice())).collect();
    tree(&refs)
}

fn status_of(checks: &[Check], name: &str) -> Status {
    checks.iter().find(|c| c.name == name).unwrap_or_else(|| panic!("no check {name}")).status
}

#[test]
fn compliant_machine_passes_every_hardware_check() {
    let root = compliant();
    let checks = hardware(&host(root.path(), Some(A4000), BANNER), true);
    let not_passed: Vec<_> = checks.iter().filter(|c| c.status != Status::Pass).collect();
    assert!(not_passed.is_empty(), "{not_passed:#?}");
    assert_eq!(
        checks.iter().find(|c| c.name == "Ethernet ports").unwrap().detail,
        "enp1s0 2500 Mb/s, enp2s0 1000 Mb/s"
    );
}

#[test]
fn missing_tpm_secure_boot_and_igpu_fail() {
    let root = compliant();
    let p = root.path();
    std::fs::remove_dir_all(p.join("sys/class/tpm")).unwrap();
    std::fs::write(p.join(SECURE_BOOT_VAR.trim_start_matches('/')), [6, 0, 0, 0, 0]).unwrap();
    std::fs::write(p.join("sys/bus/pci/devices/0000:00:02.0/vendor"), "0x1a03").unwrap();
    let checks = hardware(&host(p, Some(A4000), BANNER), true);
    assert_eq!(status_of(&checks, "TPM 2.0"), Status::Fail);
    assert_eq!(status_of(&checks, "Secure Boot"), Status::Fail);
    assert_eq!(status_of(&checks, "Integrated graphics"), Status::Warn, "a BMC display is not CPU graphics");
    std::fs::remove_dir_all(p.join("sys/firmware")).unwrap();
    assert!(secure_boot(&host(p, None, BANNER)).detail.contains("UEFI"));
}

#[test]
fn tpm_resource_manager_counts_as_tpm2() {
    let root = tree(&[("/dev/tpmrm0", b"")]);
    assert_eq!(tpm(&host(root.path(), None, BANNER)).status, Status::Pass);
    let old = tree(&[("/sys/class/tpm/tpm0/tpm_version_major", b"1")]);
    assert_eq!(tpm(&host(old.path(), None, BANNER)).status, Status::Fail);
}

#[test]
fn gpu_rules_follow_the_specification() {
    let root = tempfile::tempdir().unwrap();
    let run = |gpus: &'static str, banner: &'static str| gpu(&host(root.path(), Some(gpus), banner));
    let geforce =
        run("NVIDIA GeForce RTX 3090, 24576, 8.6, [N/A]\nNVIDIA GeForce RTX 3090, 24576, 8.6, [N/A]\n", BANNER);
    assert_eq!(status_of(&geforce, "GPU model"), Status::Fail);
    assert!(geforce[0].detail.contains("GPU 0 of 2"));
    assert_eq!(status_of(&geforce, "GPU ECC"), Status::Fail);
    let turing = run("Quadro RTX 4000, 8192, 7.5, [N/A]\n", BANNER);
    assert_eq!(status_of(&turing, "GPU memory"), Status::Fail);
    assert_eq!(status_of(&turing, "GPU architecture"), Status::Fail);
    let ecc_off = run("NVIDIA RTX A4000, 16376, 8.6, Disabled\n", BANNER);
    assert_eq!(status_of(&ecc_off, "GPU ECC"), Status::Warn);
    let old_driver = run(A4000, "| Driver Version: 550.54   CUDA Version: 12.4 |");
    assert_eq!(status_of(&old_driver, "NVIDIA driver"), Status::Fail);
    let blackwell = run("NVIDIA RTX PRO 4000 Blackwell, 24467, 12.0, Enabled\n", BANNER);
    assert!(blackwell.iter().all(|c| c.status == Status::Pass), "{blackwell:#?}");
    let none = gpu(&host(root.path(), None, BANNER));
    assert_eq!(none.len(), 1);
    assert_eq!(none[0].status, Status::Fail);
}

#[test]
fn small_machines_fail() {
    let root = tree(&[
        ("/etc/os-release", b"PRETTY_NAME=\"Ubuntu 22.04.4 LTS\"\nID=ubuntu\nVERSION_ID=\"22.04\"\n"),
        ("/proc/meminfo", b"MemTotal:       16303352 kB\n"),
        ("/sys/block/nvme0n1/size", b"1000215216"),
    ]);
    let h = host(root.path(), None, BANNER);
    assert_eq!(os(&h, (24, 4)).status, Status::Fail, "the CUDA build needs 24.04");
    assert_eq!(os(&h, (20, 4)).status, Status::Pass, "the CPU build runs on 20.04 and later");
    assert_eq!(memory(&h).status, Status::Fail);
    assert_eq!(nvme(&h).status, Status::Fail, "512 GB is below 1 TB");
    assert_eq!(cpu(&h).status, Status::Fail);
    let ports = ethernet(&h);
    assert_eq!(ports[0].status, Status::Fail);
    assert_eq!(ports[1].status, Status::Warn);
    let debian = tree(&[("/etc/os-release", b"ID=debian\nVERSION_ID=\"13\"\n")]);
    assert_eq!(os(&host(debian.path(), None, BANNER), (20, 4)).status, Status::Fail);
}

#[test]
fn report_fails_only_on_fail() {
    let warn = vec![check(HW, "x", Status::Warn, ""), check(HW, "y", Status::Pass, "")];
    assert!(report(&warn));
    let fail = vec![check(HW, "x", Status::Fail, "")];
    assert!(!report(&fail));
}

#[test]
fn cpu_only_appliance_skips_the_gpu_checks() {
    let root = compliant();
    let checks = hardware(&host(root.path(), None, BANNER), false);
    assert_eq!(status_of(&checks, "NVIDIA GPU"), Status::Skip);
    assert!(checks.iter().all(|c| c.status != Status::Fail), "{checks:#?}");
    assert!(!checks.iter().any(|c| c.name == "GPU model"));
}
