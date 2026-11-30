//! Vendor integrity verification.
//!
//! Verification is read-only. It never repairs, rewrites, or deletes vendor
//! content, even when it finds a mismatch. Every problem is reported with a
//! stable code so CI and machines can reason about it.

mod tree;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

use crate::{
    config::ResolvedConsumer,
    lockfile::{read_checksum_file, Lockfile},
    model::{DependencySnapshot, GitSourcesFile, ProvenanceFile},
    paths,
    source::parse_source,
};

/// Current verification report schema.
pub const VERIFY_SCHEMA_VERSION: u32 = 1;

/// Verification inputs.
#[derive(Debug, Clone)]
pub struct VerifyOptions {
    /// Directory containing generated metadata.
    pub metadata_dir: PathBuf,
    /// Cargo vendor directory.
    pub vendor_dir: PathBuf,
    /// Consumer manifest, used to detect a changed lockfile.
    pub manifest_path: Option<PathBuf>,
    /// Downgrade lockfile freshness errors to warnings. This does not relax
    /// checksum verification.
    pub allow_lockfile_change: bool,
}

impl VerifyOptions {
    /// Build options from a resolved consumer.
    pub fn for_consumer(consumer: &ResolvedConsumer, allow_lockfile_change: bool) -> Self {
        Self {
            metadata_dir: consumer.metadata_dir.clone(),
            vendor_dir: consumer.vendor_dir.clone(),
            manifest_path: Some(consumer.manifest_path.clone()),
            allow_lockfile_change,
        }
    }
}

/// Result of verifying a vendor tree.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VerificationReport {
    /// Schema version.
    pub schema_version: u32,
    /// Vendor directory that was checked.
    pub vendor_dir: String,
    /// Metadata directory that supplied the approved snapshot.
    pub metadata_dir: String,
    /// True when no error-severity finding was produced.
    pub ok: bool,
    /// Number of expected package directories checked.
    pub package_count: usize,
    /// Number of files whose checksums were recomputed.
    pub file_count: usize,
    /// Number of error findings.
    pub error_count: usize,
    /// Number of warning findings.
    pub warning_count: usize,
    /// Sorted findings.
    pub findings: Vec<Finding>,
}

/// Severity of a verification finding.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    /// Informational only.
    Info,
    /// Needs review but does not fail verification by itself.
    Warning,
    /// Fails verification.
    Error,
}

/// One verification finding.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct Finding {
    /// Stable machine-readable code.
    pub code: String,
    /// Severity.
    pub severity: Severity,
    /// Package name, when the finding applies to one package.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package: Option<String>,
    /// Relative path, when the finding applies to a file or directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Human-readable explanation.
    pub message: String,
}

impl Finding {
    fn error(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_owned(),
            severity: Severity::Error,
            package: None,
            path: None,
            message: message.into(),
        }
    }

    fn warning(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_owned(),
            severity: Severity::Warning,
            package: None,
            path: None,
            message: message.into(),
        }
    }

    fn package(mut self, package: &str) -> Self {
        self.package = Some(package.to_owned());
        self
    }

    fn path(mut self, path: impl Into<String>) -> Self {
        self.path = Some(path.into());
        self
    }
}

/// Verify a resolved consumer's vendor tree.
pub fn verify_consumer(
    consumer: &ResolvedConsumer,
    allow_lockfile_change: bool,
) -> Result<VerificationReport> {
    verify(&VerifyOptions::for_consumer(
        consumer,
        allow_lockfile_change,
    ))
}

/// Verify a vendor tree against an approved snapshot.
pub fn verify(options: &VerifyOptions) -> Result<VerificationReport> {
    let mut report = VerificationReport {
        schema_version: VERIFY_SCHEMA_VERSION,
        vendor_dir: options.vendor_dir.display().to_string(),
        metadata_dir: options.metadata_dir.display().to_string(),
        ok: true,
        package_count: 0,
        file_count: 0,
        error_count: 0,
        warning_count: 0,
        findings: Vec::new(),
    };

    let packages_path = options.metadata_dir.join("packages.json");
    if !packages_path.is_file() {
        report.findings.push(
            Finding::error(
                "missing_metadata",
                format!(
                    "approved package snapshot is missing at {}; run `cognix-vendor discover` or `sync`",
                    packages_path.display()
                ),
            )
            .path(packages_path.display().to_string()),
        );
        verify_vendor_shape(&options.vendor_dir, &mut report);
        finalize(&mut report);
        return Ok(report);
    }

    let snapshot = DependencySnapshot::read(&packages_path)?;
    let checksum_path = options.metadata_dir.join("lockfile.sha256");
    match read_checksum_file(&checksum_path) {
        Ok(Some(sidecar_hash)) => {
            if snapshot.lockfile_sha256.as_deref() != Some(sidecar_hash.as_str()) {
                report.findings.push(Finding::error(
                    "metadata_inconsistent",
                    format!(
                        "lockfile.sha256 ({sidecar_hash}) does not match packages.json ({})",
                        snapshot.lockfile_sha256.as_deref().unwrap_or("missing")
                    ),
                ));
            }
        }
        Ok(None) => report.findings.push(Finding::error(
            "missing_metadata",
            format!(
                "lockfile.sha256 is missing at {}; regenerate metadata",
                checksum_path.display()
            ),
        )),
        Err(error) => report.findings.push(Finding::error(
            "invalid_metadata",
            format!("cannot read {}: {error:#}", checksum_path.display()),
        )),
    }

    verify_metadata_documents(&options.metadata_dir, &snapshot, &mut report)?;
    verify_current_lockfile(options, &snapshot, &mut report)?;
    tree::verify_vendor_tree(&options.vendor_dir, &snapshot, &mut report)?;

    finalize(&mut report);
    Ok(report)
}

/// Verify only the vendor tree against an in-memory snapshot.
///
/// This is used by synchronization before committing a staged vendor tree.
/// Metadata-document checks are intentionally skipped because the staged
/// metadata does not exist yet.
pub fn verify_snapshot(
    vendor_dir: &Path,
    snapshot: &DependencySnapshot,
) -> Result<VerificationReport> {
    let mut report = VerificationReport {
        schema_version: VERIFY_SCHEMA_VERSION,
        vendor_dir: vendor_dir.display().to_string(),
        metadata_dir: String::new(),
        ok: true,
        package_count: 0,
        file_count: 0,
        error_count: 0,
        warning_count: 0,
        findings: Vec::new(),
    };
    tree::verify_vendor_tree(vendor_dir, snapshot, &mut report)?;
    finalize(&mut report);
    Ok(report)
}

fn finalize(report: &mut VerificationReport) {
    report.findings.sort();
    report.error_count = report
        .findings
        .iter()
        .filter(|finding| finding.severity == Severity::Error)
        .count();
    report.warning_count = report
        .findings
        .iter()
        .filter(|finding| finding.severity == Severity::Warning)
        .count();
    report.ok = report.error_count == 0;
}

fn verify_metadata_documents(
    metadata_dir: &Path,
    snapshot: &DependencySnapshot,
    report: &mut VerificationReport,
) -> Result<()> {
    let git_path = metadata_dir.join("git-sources.json");
    if !git_path.is_file() {
        report.findings.push(
            Finding::error(
                "missing_metadata",
                format!("{} is missing; regenerate metadata", git_path.display()),
            )
            .path(git_path.display().to_string()),
        );
    } else {
        match crate::paths::read_json::<GitSourcesFile>(&git_path) {
            Ok(git_sources) => {
                if git_sources.lockfile_sha256 != snapshot.lockfile_sha256 {
                    report.findings.push(Finding::error(
                        "metadata_inconsistent",
                        "git-sources.json was generated from a different lockfile",
                    ));
                }
                let recorded: BTreeSet<(String, String)> = git_sources
                    .sources
                    .iter()
                    .flat_map(|source| {
                        source
                            .packages
                            .iter()
                            .map(|package| (package.name.clone(), package.version.clone()))
                    })
                    .collect();
                for package in snapshot.vendorable_packages() {
                    if package.source_kind == crate::source::SourceKind::Git
                        && !recorded.contains(&(package.name.clone(), package.version.clone()))
                    {
                        report.findings.push(
                            Finding::error(
                                "metadata_inconsistent",
                                format!(
                                    "Git package {} {} is missing from git-sources.json",
                                    package.name, package.version
                                ),
                            )
                            .package(&package.name),
                        );
                    }
                }
            }
            Err(error) => report.findings.push(Finding::error(
                "invalid_metadata",
                format!("cannot parse {}: {error:#}", git_path.display()),
            )),
        }
    }

    let provenance_path = metadata_dir.join("provenance.json");
    if provenance_path.is_file() {
        match crate::paths::read_json::<ProvenanceFile>(&provenance_path) {
            Ok(provenance) => {
                if provenance.lockfile.sha256 != snapshot.lockfile_sha256 {
                    report.findings.push(Finding::warning(
                        "metadata_inconsistent",
                        "provenance.json records a different lockfile checksum",
                    ));
                }
                if let Some(vendor) = provenance.vendor {
                    if vendor.package_count != snapshot.vendorable_packages().count() {
                        report.findings.push(Finding::warning(
                            "metadata_inconsistent",
                            format!(
                                "provenance.json vendor package count {} does not match snapshot count {}",
                                vendor.package_count,
                                snapshot.vendorable_packages().count()
                            ),
                        ));
                    }
                }
            }
            Err(error) => report.findings.push(Finding::warning(
                "invalid_metadata",
                format!("cannot parse {}: {error:#}", provenance_path.display()),
            )),
        }
    } else {
        report.findings.push(Finding::warning(
            "missing_metadata",
            format!(
                "{} is missing; regenerate metadata",
                provenance_path.display()
            ),
        ));
    }

    let sbom_path = metadata_dir.join("sbom.json");
    if !sbom_path.is_file() {
        report.findings.push(Finding::warning(
            "missing_metadata",
            format!("{} is missing; regenerate metadata", sbom_path.display()),
        ));
    }
    Ok(())
}

fn verify_current_lockfile(
    options: &VerifyOptions,
    snapshot: &DependencySnapshot,
    report: &mut VerificationReport,
) -> Result<()> {
    let Some(manifest_path) = &options.manifest_path else {
        return Ok(());
    };
    let Some(lockfile_path) = find_lockfile(manifest_path) else {
        report.findings.push(Finding::warning(
            "lockfile_missing",
            format!(
                "could not locate Cargo.lock near {}",
                manifest_path.display()
            ),
        ));
        return Ok(());
    };
    let current_hash = paths::sha256_file(&lockfile_path)?;
    if snapshot.lockfile_sha256.as_deref() != Some(current_hash.as_str()) {
        let finding = Finding::error(
            "lockfile_changed",
            format!(
                "Cargo.lock at {} changed after metadata generation; approved snapshot is stale",
                lockfile_path.display()
            ),
        )
        .path(lockfile_path.display().to_string());
        if options.allow_lockfile_change {
            let mut warning = finding;
            warning.severity = Severity::Warning;
            report.findings.push(warning);
        } else {
            report.findings.push(finding);
        }
        return Ok(());
    }

    let current = Lockfile::read(&lockfile_path)?;
    for package in snapshot
        .packages
        .iter()
        .filter(|package| !package.is_workspace_member && package.source_kind.is_vendorable())
    {
        let Some(current_package) = current
            .find(&package.name, &package.version, package.source.as_deref())
            .or_else(|| current.find_by_name_version(&package.name, &package.version))
        else {
            report.findings.push(
                Finding::error(
                    "metadata_mismatch",
                    format!(
                        "package {} {} from the approved snapshot is absent from the current Cargo.lock",
                        package.name, package.version
                    ),
                )
                .package(&package.name),
            );
            continue;
        };
        if let (Some(expected), Some(actual)) = (
            package.checksum.as_deref(),
            current_package.checksum.as_deref(),
        ) {
            if expected != actual {
                report.findings.push(
                    Finding::error(
                        "checksum_mismatch",
                        format!(
                            "lockfile checksum changed for {} {}",
                            package.name, package.version
                        ),
                    )
                    .package(&package.name),
                );
            }
        }
        if let Some(git) = &package.git {
            let current_git = current_package
                .source
                .as_deref()
                .map(parse_source)
                .and_then(|parsed| match parsed {
                    crate::source::ParsedSource::Git(git) => Some(git),
                    _ => None,
                });
            if let Some(current_git) = current_git {
                if git.resolved_revision != current_git.resolved_revision {
                    report.findings.push(
                        Finding::error(
                            "git_revision_changed",
                            format!(
                                "Git revision for {} {} changed from {} to {}",
                                package.name,
                                package.version,
                                git.resolved_revision.as_deref().unwrap_or("unknown"),
                                current_git
                                    .resolved_revision
                                    .as_deref()
                                    .unwrap_or("unknown")
                            ),
                        )
                        .package(&package.name),
                    );
                }
            }
        }
    }
    Ok(())
}

fn verify_vendor_shape(vendor_dir: &Path, report: &mut VerificationReport) {
    if !vendor_dir.exists() {
        report.findings.push(
            Finding::error(
                "vendor_missing",
                format!(
                    "vendor directory does not exist: {}; run `cognix-vendor sync`",
                    vendor_dir.display()
                ),
            )
            .path(vendor_dir.display().to_string()),
        );
    } else if !vendor_dir.is_dir() {
        report.findings.push(Finding::error(
            "vendor_missing",
            format!("vendor path is not a directory: {}", vendor_dir.display()),
        ));
    }
}

fn find_lockfile(manifest_path: &Path) -> Option<PathBuf> {
    let mut current = manifest_path.parent()?;
    loop {
        let candidate = current.join("Cargo.lock");
        if candidate.is_file() {
            return Some(candidate);
        }
        current = current.parent()?;
    }
}

/// Render a verification report for terminals.
pub fn render_text(report: &VerificationReport) -> String {
    let mut output = String::new();
    output.push_str(&format!("Vendor: {}\n", report.vendor_dir));
    output.push_str(&format!("Metadata: {}\n", report.metadata_dir));
    output.push_str(&format!(
        "Packages: {}  Files: {}  Errors: {}  Warnings: {}\n",
        report.package_count, report.file_count, report.error_count, report.warning_count
    ));
    if report.findings.is_empty() {
        output.push_str("Result: OK\n");
        return output;
    }
    output.push_str(&format!(
        "Result: {}\n",
        if report.ok {
            "OK with warnings"
        } else {
            "FAILED"
        }
    ));
    for finding in &report.findings {
        let location = finding
            .package
            .as_ref()
            .map(|package| format!(" [{package}]"))
            .unwrap_or_default();
        output.push_str(&format!(
            "{:?} {}{}: {}\n",
            finding.severity, finding.code, location, finding.message
        ));
    }
    output
}

#[cfg(test)]
mod tests;
