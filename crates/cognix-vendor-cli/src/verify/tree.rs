//! Vendor tree checks: directory shape, per-package checksums, and manifests.

use anyhow::{Context, Result};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};
use walkdir::WalkDir;

use super::{verify_vendor_shape, Finding, VerificationReport};
use crate::{
    model::{DependencySnapshot, PackageRecord},
    paths,
};

#[derive(Debug, Deserialize)]
pub(super) struct CargoChecksumFile {
    #[serde(default)]
    files: BTreeMap<String, String>,
    #[serde(default)]
    package: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ManifestPackage {
    package: Option<ManifestPackageFields>,
}

#[derive(Debug, Deserialize)]
struct ManifestPackageFields {
    name: Option<String>,
    version: Option<String>,
}

pub(super) fn verify_vendor_tree(
    vendor_dir: &Path,
    snapshot: &DependencySnapshot,
    report: &mut VerificationReport,
) -> Result<()> {
    if !vendor_dir.is_dir() {
        verify_vendor_shape(vendor_dir, report);
        return Ok(());
    }

    let mut directories: BTreeMap<String, PathBuf> = BTreeMap::new();
    for entry in fs::read_dir(vendor_dir)
        .with_context(|| format!("reading vendor directory {}", vendor_dir.display()))?
    {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let name = entry.file_name().to_string_lossy().to_string();
        if name == ".gitkeep" {
            continue;
        }
        if file_type.is_symlink() {
            report.findings.push(
                Finding::error(
                    "symlink_in_vendor",
                    format!("vendor entry {name} is a symbolic link; refusing to follow it"),
                )
                .path(name),
            );
            continue;
        }
        if file_type.is_dir() {
            directories.insert(name, entry.path());
        } else {
            report.findings.push(
                Finding::error(
                    "unexpected_entry",
                    format!("unexpected non-directory entry in vendor directory: {name}"),
                )
                .path(name),
            );
        }
    }

    let mut used: BTreeSet<String> = BTreeSet::new();
    for package in snapshot.vendorable_packages() {
        let Some(directory_name) = find_package_directory(package, &directories) else {
            report.findings.push(
                Finding::error(
                    "missing_package",
                    format!(
                        "expected vendored package {} {} is missing from {}",
                        package.name,
                        package.version,
                        vendor_dir.display()
                    ),
                )
                .package(&package.name),
            );
            continue;
        };
        if used.contains(&directory_name) {
            report.findings.push(
                Finding::error(
                    "package_directory_collision",
                    format!(
                        "multiple approved packages map to vendor directory {directory_name}; refusing to reuse it"
                    ),
                )
                .package(&package.name),
            );
            continue;
        }
        used.insert(directory_name.clone());
        report.package_count += 1;
        let package_dir = directories
            .get(&directory_name)
            .expect("directory was found by name");
        verify_package(package, package_dir, &directory_name, report)?;
    }

    for name in directories.keys() {
        if !used.contains(name) {
            report.findings.push(
                Finding::error(
                    "unexpected_package",
                    format!(
                        "vendor directory {name} does not correspond to an approved registry or Git package"
                    ),
                )
                .path(name),
            );
        }
    }
    Ok(())
}

fn find_package_directory(
    package: &PackageRecord,
    directories: &BTreeMap<String, PathBuf>,
) -> Option<String> {
    let exact = format!("{}-{}", package.name, package.version);
    if directories.contains_key(&exact) {
        return Some(exact);
    }
    let prefix = format!("{exact}-");
    directories
        .keys()
        .find(|name| name.starts_with(&prefix))
        .cloned()
}

fn verify_package(
    package: &PackageRecord,
    package_dir: &Path,
    directory_name: &str,
    report: &mut VerificationReport,
) -> Result<()> {
    let checksum_path = package_dir.join(".cargo-checksum.json");
    if !checksum_path.is_file() {
        report.findings.push(
            Finding::error(
                "missing_checksum_metadata",
                format!("{directory_name}/.cargo-checksum.json is missing"),
            )
            .package(&package.name)
            .path(format!("{directory_name}/.cargo-checksum.json")),
        );
        return Ok(());
    }

    let checksum: CargoChecksumFile = match fs::read(&checksum_path)
        .with_context(|| format!("reading {}", checksum_path.display()))
        .and_then(|bytes| {
            serde_json::from_slice(&bytes)
                .with_context(|| format!("parsing {}", checksum_path.display()))
        }) {
        Ok(checksum) => checksum,
        Err(error) => {
            report.findings.push(
                Finding::error(
                    "invalid_checksum_metadata",
                    format!("cannot parse {directory_name}/.cargo-checksum.json: {error:#}"),
                )
                .package(&package.name)
                .path(format!("{directory_name}/.cargo-checksum.json")),
            );
            return Ok(());
        }
    };

    if let Some(package_hash) = &checksum.package {
        if package_hash.len() != 64 || !package_hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            report.findings.push(
                Finding::error(
                    "invalid_checksum_metadata",
                    format!(
                        "{directory_name}/.cargo-checksum.json has an invalid package checksum"
                    ),
                )
                .package(&package.name),
            );
        } else if let Some(expected) = &package.checksum {
            if !package_hash.eq_ignore_ascii_case(expected) {
                report.findings.push(
                    Finding::error(
                        "checksum_mismatch",
                        format!(
                            "package archive checksum for {} {} does not match Cargo.lock",
                            package.name, package.version
                        ),
                    )
                    .package(&package.name)
                    .path(format!("{directory_name}/.cargo-checksum.json")),
                );
            }
        }
    } else if package.source_kind == crate::source::SourceKind::Registry {
        report.findings.push(
            Finding::error(
                "missing_checksum_metadata",
                format!(
                    "{directory_name}/.cargo-checksum.json has no package checksum for a registry package"
                ),
            )
            .package(&package.name)
            .path(format!("{directory_name}/.cargo-checksum.json")),
        );
    }

    verify_package_manifest(package, package_dir, directory_name, report)?;

    for (relative_name, expected) in &checksum.files {
        let relative = PathBuf::from(relative_name.replace('\\', "/"));
        if !paths::is_safe_relative(&relative) {
            report.findings.push(
                Finding::error(
                    "unsafe_checksum_path",
                    format!(
                        "unsafe path in {directory_name}/.cargo-checksum.json: {relative_name}"
                    ),
                )
                .package(&package.name)
                .path(relative_name.clone()),
            );
            continue;
        }
        let file_path = package_dir.join(&relative);
        let metadata = match fs::symlink_metadata(&file_path) {
            Ok(metadata) => metadata,
            Err(_) => {
                report.findings.push(
                    Finding::error(
                        "missing_file",
                        format!("vendored file is missing: {directory_name}/{relative_name}"),
                    )
                    .package(&package.name)
                    .path(format!("{directory_name}/{relative_name}")),
                );
                continue;
            }
        };
        if metadata.file_type().is_symlink() {
            report.findings.push(
                Finding::error(
                    "symlink_in_vendor",
                    format!("vendored file is a symbolic link: {directory_name}/{relative_name}"),
                )
                .package(&package.name)
                .path(format!("{directory_name}/{relative_name}")),
            );
            continue;
        }
        if !metadata.is_file() {
            report.findings.push(
                Finding::error(
                    "missing_file",
                    format!(
                        "vendored path is not a regular file: {directory_name}/{relative_name}"
                    ),
                )
                .package(&package.name)
                .path(format!("{directory_name}/{relative_name}")),
            );
            continue;
        }
        if expected.len() != 64 || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
            report.findings.push(
                Finding::error(
                    "invalid_checksum_metadata",
                    format!(
                        "invalid SHA-256 digest for {directory_name}/{relative_name} in .cargo-checksum.json"
                    ),
                )
                .package(&package.name)
                .path(format!("{directory_name}/{relative_name}")),
            );
            continue;
        }
        let actual = match paths::sha256_file(&file_path) {
            Ok(actual) => actual,
            Err(error) => {
                report.findings.push(
                    Finding::error(
                        "unreadable_file",
                        format!("cannot read {directory_name}/{relative_name}: {error:#}"),
                    )
                    .package(&package.name)
                    .path(format!("{directory_name}/{relative_name}")),
                );
                continue;
            }
        };
        report.file_count += 1;
        if !actual.eq_ignore_ascii_case(expected) {
            report.findings.push(
                Finding::error(
                    "modified_file",
                    format!(
                        "checksum mismatch for {directory_name}/{relative_name}: expected {expected}, got {actual}"
                    ),
                )
                .package(&package.name)
                .path(format!("{directory_name}/{relative_name}")),
            );
        }
    }

    let listed: BTreeSet<String> = checksum
        .files
        .keys()
        .map(|name| name.replace('\\', "/"))
        .collect();
    for entry in WalkDir::new(package_dir).follow_links(false) {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                report.findings.push(
                    Finding::error(
                        "unreadable_file",
                        format!("cannot walk {directory_name}: {error}"),
                    )
                    .package(&package.name),
                );
                continue;
            }
        };
        if entry.path() == package_dir {
            continue;
        }
        let relative = match entry.path().strip_prefix(package_dir) {
            Ok(relative) => relative.to_string_lossy().replace('\\', "/"),
            Err(_) => continue,
        };
        if relative == ".cargo-checksum.json" {
            continue;
        }
        if entry.file_type().is_symlink() {
            report.findings.push(
                Finding::error(
                    "symlink_in_vendor",
                    format!("unexpected symbolic link {directory_name}/{relative}"),
                )
                .package(&package.name)
                .path(format!("{directory_name}/{relative}")),
            );
        } else if entry.file_type().is_file() && !listed.contains(&relative) {
            report.findings.push(
                Finding::error(
                    "unexpected_file",
                    format!(
                        "file {directory_name}/{relative} is not listed in .cargo-checksum.json"
                    ),
                )
                .package(&package.name)
                .path(format!("{directory_name}/{relative}")),
            );
        }
    }
    Ok(())
}

fn verify_package_manifest(
    package: &PackageRecord,
    package_dir: &Path,
    directory_name: &str,
    report: &mut VerificationReport,
) -> Result<()> {
    let manifest_path = package_dir.join("Cargo.toml");
    let bytes = match fs::read(&manifest_path) {
        Ok(bytes) => bytes,
        Err(_) => {
            report.findings.push(
                Finding::error(
                    "missing_file",
                    format!("{directory_name}/Cargo.toml is missing"),
                )
                .package(&package.name),
            );
            return Ok(());
        }
    };
    let manifest: ManifestPackage = match toml::from_str(&String::from_utf8_lossy(&bytes)) {
        Ok(manifest) => manifest,
        Err(error) => {
            report.findings.push(
                Finding::warning(
                    "unreadable_manifest",
                    format!("cannot parse {directory_name}/Cargo.toml: {error}"),
                )
                .package(&package.name),
            );
            return Ok(());
        }
    };
    if let Some(fields) = manifest.package {
        if let Some(name) = fields.name {
            if name != package.name {
                report.findings.push(
                    Finding::error(
                        "package_identity_mismatch",
                        format!(
                            "{directory_name}/Cargo.toml declares package `{name}`, expected `{}`",
                            package.name
                        ),
                    )
                    .package(&package.name),
                );
            }
        }
        if let Some(version) = fields.version {
            if version != package.version {
                report.findings.push(
                    Finding::error(
                        "package_identity_mismatch",
                        format!(
                            "{directory_name}/Cargo.toml declares version {version}, expected {}",
                            package.version
                        ),
                    )
                    .package(&package.name),
                );
            }
        }
    }
    Ok(())
}
