//! `cognix-vendor status` and `cognix-vendor diff`.

use anyhow::Result;
use std::path::Path;

use crate::{
    cli::ReportFormat,
    commands::{emit, Context},
    config::PathOverrides,
    error::CliFailure,
    report,
};

/// Which status report to render.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusMode {
    /// Full dependency status report.
    Summary,
    /// Only the added/removed/changed package diff.
    Diff,
}

pub fn run(
    context: &Context,
    overrides: &PathOverrides,
    format: ReportFormat,
    output: Option<&Path>,
    no_fail: bool,
    offline: bool,
    mode: StatusMode,
) -> Result<()> {
    let consumer = context.resolve(overrides)?;
    let status = report::status(&consumer, &context.config_policy(), offline)?;
    let up_to_date = status.up_to_date;
    match mode {
        StatusMode::Summary => emit(format, &status, status.render_text(), output)?,
        StatusMode::Diff => emit(format, &status.diff, status.diff.render_text(), output)?,
    }
    if !up_to_date && !no_fail {
        return Err(CliFailure::Drift.into());
    }
    Ok(())
}
