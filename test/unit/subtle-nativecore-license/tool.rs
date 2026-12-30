use chrono::TimeDelta;
use native_core::keystore::{FileKeyStore, MachineIds};

use super::*;

struct Bench {
    dir: tempfile::TempDir,
    home: Home,
    store: FileKeyStore,
}

impl Bench {
    /// A home with a root key, an issuing key and an encrypted model, and a request from an appliance.
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let home = Home(dir.path().join("home"));
        home.new_root("root-1").unwrap();
        home.new_issuing("issuing-1", &home.0.join("root/root-1.key"), 730, now()).unwrap();
        let tensor = candle_core::Tensor::arange(0f32, 8., &candle_core::Device::Cpu).unwrap();
        let model = dir.path().join("m.safetensors");
        std::fs::write(&model, safetensors::serialize([("w", &tensor)], None).unwrap()).unwrap();
        let args = ModelArgs {
            product: "supspect".into(),
            version: "1.0.0".into(),
            input: model,
            out: dir.path().join("m.snm"),
        };
        encrypt_model(&home, &args).unwrap();

        let ids = MachineIds { machine_id: "m".into(), disk_serials: vec!["d".into()] };
        let store = FileKeyStore::create(&dir.path().join("k"), &ids).unwrap();
        let request = ProvisioningRequest::new(&store, "Hospital", "0").unwrap();
        std::fs::write(dir.path().join("request.json"), serde_json::to_vec(&request).unwrap()).unwrap();
        Self { dir, home, store }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn root(&self) -> PathBuf {
        self.home.0.join("root/root-1.pub")
    }

    fn issue_args(&self, product: &str) -> IssueArgs {
        IssueArgs {
            request: self.path("request.json"),
            issuing_key: "issuing-1".into(),
            products: vec![product.parse().unwrap()],
            expires: (now() + TimeDelta::days(300)).date_naive(),
            out: self.path("license.json"),
        }
    }

    fn revoke_args(&self, previous: Option<&str>, out: &str) -> RevokeArgs {
        RevokeArgs {
            previous: previous.map(|p| self.path(p)),
            first: previous.is_none(),
            root: Some(self.root()),
            issuing_key: "issuing-1".into(),
            licenses: vec!["L1".into()],
            issuing_keys: vec![],
            out: self.path(out),
        }
    }
}

#[track_caller]
fn refused<T>(result: Result<T>, why: &str) {
    let error = format!("{:#}", result.err().expect("accepted"));
    assert!(error.contains(why), "refused for another reason: {error}");
}

#[test]
fn an_issued_license_opens_the_model_on_its_appliance() {
    let b = Bench::new();
    let result = issue(&b.home, &b.issue_args("supspect:1.0.0:cpu"), now()).unwrap();
    let shown = verify(&b.path("license.json"), Some(&b.root())).unwrap();
    assert_eq!(shown["content"]["license_id"], result["license_id"]);
    assert_eq!(shown["appliance_id"], result["appliance_id"]);

    let signed = read_signed(&b.path("license.json")).unwrap();
    let verified = License::verify(&signed, &roots(Some(&b.root())).unwrap()).unwrap();
    verified.check(&b.store, None, None, now()).unwrap();
    let key = verified.license.model_key("supspect", "1.0.0", &b.store).unwrap();
    let (_, model) = model_file::decrypt(&b.path("m.snm"), &key).unwrap();
    assert_eq!(*model, std::fs::read(b.path("m.safetensors")).unwrap());
}

#[test]
fn a_license_breaking_the_rules_is_not_issued() {
    let b = Bench::new();
    refused(issue(&b.home, &b.issue_args("supspect:1.0.0:cpu,cuda"), now()), "only supspect on the CPU");
    refused(issue(&b.home, &b.issue_args("supspect:9.9.9:cpu"), now()), "no data key");
    refused(issue(&b.home, &b.issue_args("supspect:../1.0.0:cpu"), now()), "not a valid name");
    let mut args = b.issue_args("supspect:1.0.0:cpu");
    args.expires = (now() + TimeDelta::days(400)).date_naive();
    refused(issue(&b.home, &args, now()), "at most 366 days");
    args.expires = (now() - TimeDelta::days(1)).date_naive();
    refused(issue(&b.home, &args, now()), "has passed");
    let args = b.issue_args("supspect:1.0.0:cpu");
    refused(issue(&b.home, &args, now() + TimeDelta::days(-1)), "may sign only from");
    assert!(!args.out.exists(), "nothing was written");

    issue(&b.home, &args, now()).unwrap();
    refused(issue(&b.home, &args, now()), "creating");
}

#[test]
fn keys_are_private_and_never_replaced() {
    use std::os::unix::fs::PermissionsExt;
    let b = Bench::new();
    for file in ["root/root-1.key", "issuing/issuing-1.key", "models/supspect/1.0.0.key"] {
        let mode = std::fs::metadata(b.home.0.join(file)).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "{file}");
    }
    assert!(b.home.new_root("root-1").is_err());
    assert!(b.home.new_issuing("issuing-1", &b.home.0.join("root/root-1.key"), 730, now()).is_err());
    assert!(b.home.new_model_key("supspect", "1.0.0").is_err());
    assert!(b.home.new_root("../evil").is_err());
}

#[test]
fn revocation_lists_grow_from_the_previous_one() {
    let b = Bench::new();
    assert_eq!(revoke(&b.home, &b.revoke_args(None, "r1.json"), now()).unwrap()["number"], 1);
    let mut args = b.revoke_args(Some("r1.json"), "r2.json");
    args.licenses = vec!["L2".into()];
    revoke(&b.home, &args, now()).unwrap();
    let list = verify(&b.path("r2.json"), Some(&b.root())).unwrap();
    assert_eq!(list["content"]["number"], 2);
    assert_eq!(list["content"]["licenses"], json!(["L1", "L2"]));

    let mut args = b.revoke_args(Some("r2.json"), "r3.json");
    args.issuing_keys = vec!["issuing-1".into()];
    refused(revoke(&b.home, &args, now()), "sign it with another issuing key");
    args.licenses.clear();
    args.issuing_keys.clear();
    refused(revoke(&b.home, &args, now()), "name a license");
}

#[test]
fn product_arguments_parse() {
    let p: ProductArg = "supct:2.1:cpu,cuda".parse().unwrap();
    assert_eq!((p.name.as_str(), p.version.as_str()), ("supct", "2.1"));
    assert_eq!(p.devices, [LicensedDevice::Cpu, LicensedDevice::Cuda]);
    assert!("supct:2.1".parse::<ProductArg>().is_err());
    assert!("supct:2.1:tpu".parse::<ProductArg>().is_err());
}
