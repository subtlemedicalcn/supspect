use super::*;
use crate::keystore::{FileKeyStore, MachineIds};

struct Bench {
    _dir: tempfile::TempDir,
    store: FileKeyStore,
    roots: Vec<RootKey>,
    root: SigningKey,
    issuing: SigningKey,
    certificate: Signed,
    model: ModelKey,
}

fn key() -> SigningKey {
    SigningKey::from_bytes(ModelKey::generate().as_bytes())
}

fn at(day: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(1_800_000_000, 0).unwrap() + TimeDelta::days(day)
}

fn store() -> (tempfile::TempDir, FileKeyStore) {
    let dir = tempfile::tempdir().unwrap();
    let ids = MachineIds { machine_id: "m".into(), disk_serials: vec!["d".into()] };
    let store = FileKeyStore::create(&dir.path().join("k"), &ids).unwrap();
    (dir, store)
}

impl Bench {
    fn new() -> Self {
        let (dir, store) = store();
        let (root, issuing) = (key(), key());
        let certificate =
            Certificate::issue("issuing-1", &issuing.verifying_key(), at(0), 730, "root-1", &root).unwrap();
        let roots = vec![RootKey { key_id: "root-1".into(), key: root.verifying_key() }];
        Self { _dir: dir, store, roots, root, issuing, certificate, model: ModelKey::generate() }
    }

    fn license(&self) -> License {
        let request = ProvisioningRequest::new(&self.store, "Hospital", "0").unwrap();
        let mut license = License::for_request(&request, "L1".into(), at(1), at(300));
        let model = LicensedModel::wrap("L1", "supspect", "1.0.0", &self.model, &self.store.public_key()).unwrap();
        license.products.push(LicensedProduct {
            name: "supspect".into(),
            devices: vec![LicensedDevice::Cpu],
            models: vec![model],
        });
        license
    }

    fn sign(&self, license: &License) -> Signed {
        Signed::sign(Kind::License, license, "issuing-1", &self.issuing, Some(&self.certificate)).unwrap()
    }

    fn verify(&self, license: &License) -> Result<VerifiedLicense> {
        License::verify(&self.sign(license), &self.roots)
    }

    fn check(&self, license: &License, revoked: Option<&RevocationList>) -> Result<()> {
        self.verify(license)?.check(&self.store, revoked, None, at(2))
    }
}

#[track_caller]
fn refused<T>(result: Result<T>, why: &str) {
    let error = format!("{:#}", result.err().expect("accepted"));
    assert!(error.contains(why), "refused for another reason: {error}");
}

#[test]
fn a_good_license_gives_the_model_key() {
    let b = Bench::new();
    let license = b.license();
    b.check(&license, None).unwrap();
    assert_eq!(license.model_key("supspect", "1.0.0", &b.store).unwrap().as_bytes(), b.model.as_bytes());
    refused(license.model_key("supspect", "2.0.0", &b.store), "does not cover");
    b.sign(&license).check_signer(at(2)).unwrap();
}

#[test]
fn a_changed_or_wrongly_signed_license_is_refused() {
    let b = Bench::new();
    let good = b.sign(&b.license());
    let mut longer = b.license();
    longer.expires_at = at(360);
    let mut bad = good.clone();
    bad.payload = BASE64.encode(serde_json::to_vec(&longer).unwrap());
    refused(License::verify(&bad, &b.roots), "damaged or altered");

    let mut bad = good.clone();
    bad.certificate = None;
    refused(License::verify(&bad, &b.roots), "certificate is missing");
    refused(License::verify(&good, &[]), "no license root key");
    let other = [RootKey { key_id: "root-2".into(), key: b.root.verifying_key() }];
    refused(License::verify(&good, &other), "not one this version trusts");
    let other = [RootKey { key_id: "root-1".into(), key: key().verifying_key() }];
    refused(License::verify(&good, &other), "issuing key's certificate");
}

#[test]
fn an_issuing_key_needs_its_own_certificate() {
    let b = Bench::new();
    let thief = key();
    let forged = Signed::sign(Kind::License, &b.license(), "issuing-1", &thief, Some(&b.certificate)).unwrap();
    refused(License::verify(&forged, &b.roots), "damaged or altered");
    assert!(forged.check_signer(at(2)).is_err());

    let own = Certificate::issue("issuing-1", &thief.verifying_key(), at(0), 730, "root-1", &thief).unwrap();
    let forged = Signed::sign(Kind::License, &b.license(), "issuing-1", &thief, Some(&own)).unwrap();
    refused(License::verify(&forged, &b.roots), "issuing key's certificate");

    let renamed = Signed::sign(Kind::License, &b.license(), "issuing-2", &b.issuing, Some(&b.certificate)).unwrap();
    refused(License::verify(&renamed, &b.roots), "for another issuing key");
}

#[test]
fn one_kind_of_signed_file_never_passes_for_another() {
    let b = Bench::new();
    let mut disguised = b.sign(&b.license());
    refused(RevocationList::verify(&disguised, &b.roots), "expected a RevocationList");
    disguised.kind = Kind::RevocationList;
    refused(RevocationList::verify(&disguised, &b.roots), "damaged or altered");
}

#[test]
fn issue_date_must_fall_in_the_certificate_but_the_license_may_outlive_it() {
    let b = Bench::new();
    let mut license = b.license();
    license.issued_at = at(700);
    license.not_before = at(700);
    license.expires_at = at(1000);
    b.verify(&license).unwrap().check(&b.store, None, None, at(999)).unwrap();
    license.issued_at = at(731);
    refused(b.verify(&license), "outside the validity");
    license.issued_at = at(-1);
    license.expires_at = at(100);
    refused(b.verify(&license), "outside the validity");
    refused(b.sign(&license).check_signer(at(731)), "may sign only from");
    assert!(Certificate::issue("i", &b.issuing.verifying_key(), at(0), 732, "r", &b.root).is_err());
}

#[test]
fn a_license_for_another_appliance_is_refused() {
    let b = Bench::new();
    let (_dir, other) = store();
    refused(b.verify(&b.license()).unwrap().check(&other, None, None, at(2)), "for another appliance");
}

#[test]
fn a_wrapped_key_cannot_move_to_another_license_or_model() {
    let b = Bench::new();
    let mut license = b.license();
    license.license_id = "L2".into();
    refused(b.check(&license, None), "does not open");
    let mut license = b.license();
    license.products[0].models[0].version = "2.0.0".into();
    refused(b.check(&license, None), "does not open");
}

#[test]
fn a_file_license_covers_only_supspect_on_the_cpu_for_a_year() {
    let b = Bench::new();
    let mut license = b.license();
    license.products[0].devices.push(LicensedDevice::Cuda);
    refused(b.verify(&license), "only supspect on the CPU");
    let mut license = b.license();
    license.products[0].name = "suppet".into();
    refused(b.verify(&license), "only supspect on the CPU");
    let mut license = b.license();
    license.expires_at = license.issued_at + TimeDelta::days(MAX_FILE_LICENSE_DAYS);
    b.verify(&license).unwrap();
    license.expires_at += TimeDelta::seconds(1);
    refused(b.verify(&license), "at most 366 days");
}

#[test]
fn dates_and_order_are_checked() {
    let b = Bench::new();
    let license = b.license();
    let verified = b.verify(&license).unwrap();
    verified.check(&b.store, None, None, at(0)).unwrap();
    refused(verified.check(&b.store, None, None, at(0) - TimeDelta::seconds(1)), "valid only from");
    assert!(!license.expired(at(300) - TimeDelta::seconds(1)));
    assert!(license.expired(at(300)));

    verified.check(&b.store, None, Some(at(1)), at(2)).unwrap();
    refused(verified.check(&b.store, None, Some(at(1) + TimeDelta::seconds(1)), at(2)), "already accepted one");
}

#[test]
fn malformed_licenses_are_refused() {
    let b = Bench::new();
    let change = |f: &dyn Fn(&mut License)| {
        let mut license = b.license();
        f(&mut license);
        b.verify(&license)
    };
    refused(change(&|l| l.format = 2), "unknown license format");
    refused(change(&|l| l.products.clear()), "names no product");
    refused(change(&|l| l.products.push(l.products[0].clone())), "licensed twice");
    refused(change(&|l| l.products[0].models.clear()), "for no model");
    refused(change(&|l| l.products[0].devices.clear()), "for no device");
    refused(change(&|l| l.site = "a\nb".into()), "site name");
    refused(change(&|l| l.expires_at = at(1)), "expires before");
}

#[test]
fn revoked_licenses_and_issuing_keys_are_refused() {
    let b = Bench::new();
    let license = b.license();
    let list = |licenses: &[&str], keys: &[&str]| {
        let own = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        RevocationList::next(None, own(licenses), own(keys), at(2))
    };
    b.check(&license, Some(&list(&["other"], &["other"]))).unwrap();
    refused(b.check(&license, Some(&list(&["L1"], &[]))), "revocation list 1 revokes license L1");
    refused(b.check(&license, Some(&list(&[], &["issuing-1"]))), "revokes its issuing key");
}

#[test]
fn revocation_lists_only_move_forward() {
    let b = Bench::new();
    let sign = |l: &RevocationList| {
        Signed::sign(Kind::RevocationList, l, "issuing-1", &b.issuing, Some(&b.certificate)).unwrap()
    };
    let first = RevocationList::next(None, ["L1".to_string()], [], at(2));
    let second = RevocationList::next(Some(&first), ["L2".to_string()], ["issuing-0".to_string()], at(3));
    assert_eq!((first.number, second.number), (1, 2));
    assert!(second.licenses.contains("L1"), "a revocation is never dropped");
    assert_eq!(RevocationList::verify(&sign(&second), &b.roots).unwrap(), second);

    first.check_successor(&second, "issuing-1").unwrap();
    second.check_successor(&second, "issuing-1").unwrap();
    refused(second.check_successor(&first, "issuing-1"), "not newer");
    let other_second = RevocationList::next(Some(&first), [], [], at(3));
    refused(second.check_successor(&other_second, "issuing-1"), "not newer");
    let third = RevocationList::next(Some(&second), [], [], at(4));
    refused(second.check_successor(&third, "issuing-0"), "which list 2 revokes");

    let own_goal = RevocationList::next(None, [], ["issuing-1".to_string()], at(2));
    refused(RevocationList::verify(&sign(&own_goal), &b.roots), "revokes the key that signed it");
}

#[test]
fn a_provisioning_request_round_trips_and_detects_damage() {
    let b = Bench::new();
    let request = ProvisioningRequest::new(&b.store, "医院", "0.0.1").unwrap();
    assert!(request.appliance_id.starts_with("snk1_") && request.appliance_id.len() == 5 + 64);
    let text = serde_json::to_vec(&request).unwrap();
    assert_eq!(ProvisioningRequest::parse(&text).unwrap(), request);
    let mut bad = request.clone();
    bad.appliance_id.pop();
    refused(ProvisioningRequest::parse(&serde_json::to_vec(&bad).unwrap()), "does not match");
    assert!(ProvisioningRequest::new(&b.store, " ", "0").is_err());
}

#[test]
fn only_test_builds_trust_the_test_root() {
    let test_root = built_in_roots().unwrap().iter().any(|r| r.key_id == "root-test");
    assert_eq!(test_root, cfg!(feature = "test-keys"));
}
