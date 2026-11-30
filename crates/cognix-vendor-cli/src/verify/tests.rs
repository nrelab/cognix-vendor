//! Verification tests.

use super::*;
use crate::model::{PackageRecord, PACKAGES_SCHEMA_VERSION};
use std::{collections::BTreeMap, fs};

fn package(name: &str, version: &str) -> PackageRecord {
    PackageRecord {
        id: format!("registry+https://index.crates.io#{name}@{version}"),
        name: name.to_owned(),
        version: version.to_owned(),
        source: Some("registry+https://index.crates.io".to_owned()),
        source_kind: crate::source::SourceKind::Registry,
        registry: Some("https://index.crates.io".to_owned()),
        git: None,
        checksum: Some("11".repeat(32)),
        license: Some("MIT".to_owned()),
        license_file: None,
        repository: None,
        description: None,
        manifest_path: None,
        is_workspace_member: false,
        targets: Vec::new(),
        features: BTreeMap::new(),
        dependencies: Vec::new(),
        resolved_dependencies: Vec::new(),
        enabled_features: Vec::new(),
    }
}

fn write_metadata(dir: &Path, snapshot: &DependencySnapshot) {
    fs::create_dir_all(dir).expect("metadata dir");
    crate::paths::write_json(&dir.join("packages.json"), snapshot).expect("packages");
    crate::lockfile::write_checksum_file(
        &dir.join("lockfile.sha256"),
        snapshot.lockfile_sha256.as_deref().unwrap(),
        "Cargo.lock",
    )
    .expect("checksum");
    let git = GitSourcesFile::from_snapshot(snapshot);
    crate::paths::write_json(&dir.join("git-sources.json"), &git).expect("git");
    crate::paths::write_json(
        &dir.join("provenance.json"),
        &crate::model::ProvenanceFile {
            schema_version: crate::model::PROVENANCE_SCHEMA_VERSION,
            generator: crate::model::GeneratorInfo::default(),
            consumer: crate::model::ConsumerProvenance {
                name: snapshot.consumer.clone(),
                manifest_path: snapshot.manifest_path.clone(),
                workspace_root_name: None,
            },
            generated_at_unix: 0,
            cargo_version: None,
            lockfile: crate::model::LockfileProvenance {
                version: 4,
                sha256: snapshot.lockfile_sha256.clone(),
                file_name: "Cargo.lock".to_owned(),
            },
            vendor: None,
            artifacts: BTreeMap::new(),
        },
    )
    .expect("provenance");
    crate::paths::write_json(&dir.join("sbom.json"), &serde_json::json!({})).expect("sbom");
}

fn write_vendor_package(
    vendor: &Path,
    name: &str,
    version: &str,
    contents: &str,
    extra: Option<&str>,
) {
    let dir = vendor.join(format!("{name}-{version}"));
    fs::create_dir_all(dir.join("src")).expect("package dir");
    fs::write(dir.join("src/lib.rs"), contents).expect("lib");
    fs::write(
        dir.join("Cargo.toml"),
        format!("[package]\nname = \"{name}\"\nversion = \"{version}\"\n"),
    )
    .expect("manifest");
    let mut files = BTreeMap::new();
    files.insert(
        "src/lib.rs".to_owned(),
        paths::sha256_bytes(contents.as_bytes()),
    );
    files.insert(
        "Cargo.toml".to_owned(),
        paths::sha256_bytes(
            format!("[package]\nname = \"{name}\"\nversion = \"{version}\"\n").as_bytes(),
        ),
    );
    let checksum = serde_json::json!({
        "files": files,
        "package": "11".repeat(32),
    });
    fs::write(
        dir.join(".cargo-checksum.json"),
        serde_json::to_vec(&checksum).expect("json"),
    )
    .expect("checksum");
    if let Some(extra) = extra {
        fs::write(dir.join(extra), "extra").expect("extra");
    }
}

fn snapshot(packages: Vec<PackageRecord>) -> DependencySnapshot {
    DependencySnapshot {
        schema_version: PACKAGES_SCHEMA_VERSION,
        consumer: "demo".to_owned(),
        manifest_path: "Cargo.toml".to_owned(),
        lockfile_path: "Cargo.lock".to_owned(),
        lockfile_sha256: Some("ab".repeat(32)),
        package_count: packages.len(),
        packages,
    }
}

#[test]
fn accepts_intact_vendor_tree() {
    let dir = tempfile::tempdir().expect("tempdir");
    let metadata = dir.path().join("metadata");
    let vendor = dir.path().join("vendor");
    let snapshot = snapshot(vec![package("demo-dep", "1.0.0")]);
    write_metadata(&metadata, &snapshot);
    write_vendor_package(&vendor, "demo-dep", "1.0.0", "pub fn x() {}", None);

    let report = verify(&VerifyOptions {
        metadata_dir: metadata,
        vendor_dir: vendor,
        manifest_path: None,
        allow_lockfile_change: false,
    })
    .expect("verify");
    assert!(report.ok, "{}", render_text(&report));
    assert_eq!(report.package_count, 1);
    assert_eq!(report.file_count, 2);
}

#[test]
fn detects_modified_source_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let metadata = dir.path().join("metadata");
    let vendor = dir.path().join("vendor");
    let snapshot = snapshot(vec![package("demo-dep", "1.0.0")]);
    write_metadata(&metadata, &snapshot);
    write_vendor_package(&vendor, "demo-dep", "1.0.0", "pub fn x() {}", None);
    fs::write(vendor.join("demo-dep-1.0.0/src/lib.rs"), "pub fn evil() {}").expect("modify");

    let report = verify(&VerifyOptions {
        metadata_dir: metadata,
        vendor_dir: vendor,
        manifest_path: None,
        allow_lockfile_change: false,
    })
    .expect("verify");
    assert!(!report.ok);
    assert!(report
        .findings
        .iter()
        .any(|finding| finding.code == "modified_file"));
}

#[test]
fn detects_missing_and_unexpected_packages() {
    let dir = tempfile::tempdir().expect("tempdir");
    let metadata = dir.path().join("metadata");
    let vendor = dir.path().join("vendor");
    let snapshot = snapshot(vec![package("demo-dep", "1.0.0")]);
    write_metadata(&metadata, &snapshot);
    fs::create_dir_all(vendor.join("stowaway-9.9.9")).expect("stowaway");

    let report = verify(&VerifyOptions {
        metadata_dir: metadata,
        vendor_dir: vendor,
        manifest_path: None,
        allow_lockfile_change: false,
    })
    .expect("verify");
    assert!(!report.ok);
    assert!(report
        .findings
        .iter()
        .any(|finding| finding.code == "missing_package"));
    assert!(report
        .findings
        .iter()
        .any(|finding| finding.code == "unexpected_package"));
}

#[test]
fn detects_unexpected_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let metadata = dir.path().join("metadata");
    let vendor = dir.path().join("vendor");
    let snapshot = snapshot(vec![package("demo-dep", "1.0.0")]);
    write_metadata(&metadata, &snapshot);
    write_vendor_package(
        &vendor,
        "demo-dep",
        "1.0.0",
        "pub fn x() {}",
        Some("evil.sh"),
    );

    let report = verify(&VerifyOptions {
        metadata_dir: metadata,
        vendor_dir: vendor,
        manifest_path: None,
        allow_lockfile_change: false,
    })
    .expect("verify");
    assert!(!report.ok);
    assert!(report
        .findings
        .iter()
        .any(|finding| finding.code == "unexpected_file"));
}

#[test]
fn missing_metadata_is_reported_without_repairing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let report = verify(&VerifyOptions {
        metadata_dir: dir.path().join("metadata"),
        vendor_dir: dir.path().join("vendor"),
        manifest_path: None,
        allow_lockfile_change: false,
    })
    .expect("verify");
    assert!(!report.ok);
    assert!(report
        .findings
        .iter()
        .any(|finding| finding.code == "missing_metadata"));
    assert!(!dir.path().join("metadata").exists());
}
