use std::os::unix::fs::{PermissionsExt, symlink};

use super::*;

const MACHINE_ID: &str = "0123456789abcdef0123456789abcdef";

fn ids(machine_id: &str, serials: &[&str]) -> MachineIds {
    MachineIds { machine_id: machine_id.into(), disk_serials: serials.iter().map(|s| s.to_string()).collect() }
}

/// A fake root file system with a machine ID and `/` mounted from `source`.
struct Fake(tempfile::TempDir);

impl Fake {
    fn new(number: &str, source: &str) -> Self {
        let f = Fake(tempfile::tempdir().unwrap());
        f.write("etc/machine-id", &format!("{MACHINE_ID}\n"));
        f.write(
            "proc/self/mountinfo",
            &format!(
                "22 31 0:21 / /sys rw - sysfs sysfs rw\n31 1 {number} / / rw,relatime shared:1 - ext4 {source} rw\n"
            ),
        );
        f
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.0.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn link(&self, target: &str, path: &str) {
        let path = self.0.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        symlink(self.0.path().join(target), path).unwrap();
    }

    /// A block device at `sys/devices/<path>`.
    fn device(&self, path: &str, number: &str) {
        let name = path.rsplit('/').next().unwrap();
        self.write(&format!("sys/devices/{path}/dev"), &format!("{number}\n"));
        self.link(&format!("sys/devices/{path}"), &format!("sys/dev/block/{number}"));
        self.link(&format!("sys/devices/{path}"), &format!("sys/class/block/{name}"));
    }

    fn disk(&self, name: &str, number: &str, serial: &str) {
        self.device(name, number);
        self.write(
            &format!("run/udev/data/b{number}"),
            &format!("S:x\nE:ID_SERIAL=Model_{serial}\nE:ID_SERIAL_SHORT={serial}\n"),
        );
    }

    fn partition(&self, disk: &str, name: &str, number: &str) {
        self.device(&format!("{disk}/{name}"), number);
        self.write(&format!("sys/devices/{disk}/{name}/partition"), "2\n");
    }

    fn slave(&self, volume: &str, below: &str) {
        let name = below.rsplit('/').next().unwrap();
        self.link(&format!("sys/devices/{below}"), &format!("sys/devices/{volume}/slaves/{name}"));
    }

    fn read(&self) -> Result<MachineIds> {
        MachineIds::read_from(self.0.path())
    }
}

#[test]
fn ids_come_from_the_disk_below_the_root_partition() {
    let f = Fake::new("259:2", "/dev/nvme0n1p2");
    f.disk("nvme0n1", "259:0", "S1");
    f.partition("nvme0n1", "nvme0n1p2", "259:2");
    f.disk("sda", "8:0", "OTHER");
    assert_eq!(f.read().unwrap(), ids(MACHINE_ID, &["S1"]));
}

#[test]
fn ids_follow_lvm_on_raid_to_every_disk() {
    let f = Fake::new("252:0", "/dev/mapper/vg-root");
    f.device("dm-0", "252:0");
    f.device("md0", "9:0");
    f.slave("dm-0", "md0");
    for (disk, part, n, serial) in [("sda", "sda1", 0, "B"), ("sdb", "sdb1", 16, "A")] {
        f.disk(disk, &format!("8:{n}"), serial);
        f.partition(disk, part, &format!("8:{}", n + 1));
        f.slave("md0", &format!("{disk}/{part}"));
    }
    assert_eq!(f.read().unwrap(), ids(MACHINE_ID, &["A", "B"]), "sorted, whatever order the disks were found in");
}

#[test]
fn ids_find_a_btrfs_root_by_its_source() {
    let f = Fake::new("0:25", "/dev/sda2");
    f.write("dev/sda2", "");
    f.disk("sda", "8:0", "S1");
    f.partition("sda", "sda2", "8:2");
    assert_eq!(f.read().unwrap().disk_serials, ["S1"]);
}

#[test]
fn ids_are_refused_without_a_disk_serial_or_machine_id() {
    let f = Fake::new("8:0", "/dev/sda");
    f.device("sda", "8:0");
    let error = format!("{:#}", f.read().unwrap_err());
    assert!(error.contains("sda reports no serial number"), "{error}");

    f.write("run/udev/data/b8:0", "E:ID_SERIAL=\n");
    assert!(f.read().is_err(), "an empty serial is no serial");
    f.write("run/udev/data/b8:0", "E:ID_SERIAL=only-long\n");
    assert_eq!(f.read().unwrap().disk_serials, ["only-long"]);

    f.write("etc/machine-id", "uninitialized\n");
    assert!(f.read().is_err());

    let error = format!("{:#}", Fake::new("0:50", "overlay").read().unwrap_err());
    assert!(error.contains("not on a disk"), "{error}");
}

#[test]
fn an_appliance_key_opens_again_on_the_same_machine() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("keys/appliance.key");
    let ids = ids(MACHINE_ID, &["S1"]);
    let created = FileKeyStore::create(&path, &ids).unwrap();
    let opened = FileKeyStore::open(&path, &ids).unwrap();
    assert_eq!(opened.public_key(), created.public_key());
    assert_eq!(opened.kind(), KeyStoreKind::File);

    let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!((mode(&path), mode(path.parent().unwrap())), (0o600, 0o700));
    assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1, "no temporary file is left");
}

#[test]
fn an_appliance_key_agrees_with_a_peer() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileKeyStore::create(&dir.path().join("k"), &ids(MACHINE_ID, &["S1"])).unwrap();
    let peer = SecretKey::random(&mut OsRng);
    let ours = store.agree(&peer.public_key()).unwrap();
    let theirs = diffie_hellman(peer.to_nonzero_scalar(), store.public_key().as_affine());
    assert_eq!(ours.raw_secret_bytes(), theirs.raw_secret_bytes());
}

#[test]
fn an_appliance_key_does_not_open_on_another_machine() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("k");
    FileKeyStore::create(&path, &ids(MACHINE_ID, &["S1", "S2"])).unwrap();
    for other in [
        ids("ffffffffffffffffffffffffffffffff", &["S1", "S2"]),
        ids(MACHINE_ID, &["S1", "S3"]),
        ids(MACHINE_ID, &["S1"]),
        ids(MACHINE_ID, &["S1S2"]),
    ] {
        let error = format!("{:#}", FileKeyStore::open(&path, &other).err().expect("opened on another machine"));
        assert!(error.contains("another machine"), "{error}");
    }
}

#[test]
fn a_changed_key_file_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("k");
    let ids = ids(MACHINE_ID, &["S1"]);
    FileKeyStore::create(&path, &ids).unwrap();
    let good: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    for field in ["salt", "nonce", "encrypted_key"] {
        let mut bytes = BASE64.decode(good[field].as_str().unwrap()).unwrap();
        bytes[0] ^= 1;
        let mut bad = good.clone();
        bad[field] = BASE64.encode(bytes).into();
        fs::write(&path, bad.to_string()).unwrap();
        assert!(FileKeyStore::open(&path, &ids).is_err(), "a changed {field} went unnoticed");
    }
    let mut short_nonce = good.clone();
    short_nonce["nonce"] = "AAAA".into();
    let mut other_format = good.clone();
    other_format["format"] = "2".into();
    for bad in [short_nonce.to_string(), other_format.to_string(), "{".into()] {
        fs::write(&path, bad).unwrap();
        assert!(FileKeyStore::open(&path, &ids).is_err());
    }
    fs::write(&path, good.to_string()).unwrap();
    FileKeyStore::open(&path, &ids).unwrap();
}

#[test]
fn an_existing_appliance_key_is_never_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("appliance.key");
    let ids = ids(MACHINE_ID, &["S1"]);
    fs::write(dir.path().join("appliance.tmp"), "left by an interrupted try").unwrap();
    let first = FileKeyStore::create(&path, &ids).unwrap();
    let error = format!("{:#}", FileKeyStore::create(&path, &ids).err().expect("replaced the key"));
    assert!(error.contains("already exists"), "{error}");
    assert_eq!(FileKeyStore::open(&path, &ids).unwrap().public_key(), first.public_key());
}

#[test]
fn public_keys_round_trip_as_text() {
    let key = SecretKey::random(&mut OsRng).public_key();
    assert_eq!(decode_public_key(&encode_public_key(&key)).unwrap(), key);
    assert!(decode_public_key("AAAA").is_err());
    assert!(decode_public_key("not base64!").is_err());
}
