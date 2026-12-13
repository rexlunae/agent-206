//! `agent206 doctor`: print the shared health report, and with `--repair`
//! offer the shared repairs one by one.
use a206_runtime::connection::Selection;
use a206_runtime::doctor::{DoctorReport, Health};
use anyhow::{Result, bail};
use std::io::BufRead;
use std::path::Path;

/// Ask a yes/no question; a closed input answers no.
pub(crate) fn confirm(question: &str) -> Result<bool> {
    use std::io::Write;
    print!("{question} [Y/n] ");
    std::io::stdout().flush()?;
    let mut answer = String::new();
    if std::io::stdin().lock().read_line(&mut answer)? == 0 {
        println!();
        return Ok(false);
    }
    let answer = answer.trim();
    Ok(answer.is_empty() || answer.eq_ignore_ascii_case("y") || answer.eq_ignore_ascii_case("yes"))
}

fn label(health: Health) -> &'static str {
    match health {
        Health::Ok => "ok",
        Health::Warning => "check",
        Health::Unknown => "unknown",
        Health::Problem => "fix",
    }
}

pub fn print(report: &DoctorReport) {
    for check in &report.checks {
        println!("{:<8} {}", label(check.health), check.finding);
        if let Some(error) = &check.error {
            println!("         cause: {error:#}");
        }
        if check.health != Health::Ok
            && let Some(recovery) = check.finding.recovery()
        {
            println!("         run: {recovery}");
        }
    }
}

/// The gateway a doctor run checks, resolved once so its checks, repairs and
/// the check after them all reach the same gateway even if the profile's
/// default changes meanwhile.
type Checked = std::result::Result<Option<a206_core::GatewayTarget>, a206_core::ErrorReport>;

fn resolved(root: &Path, selection: impl Into<Selection>) -> Checked {
    a206_runtime::connection::resolve(root, selection)
        .map_err(|error| a206_runtime::error::handle("doctor", &error))
}

async fn checked_report(root: &Path, target: Checked) -> Result<DoctorReport> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_secs();
    let facts = a206_runtime::doctor::gather_for(root, target, now).await;
    Ok(a206_runtime::doctor::evaluate(&facts))
}

/// Gather and evaluate the shared health report for this profile.
pub async fn report(root: &Path, selection: impl Into<Selection>) -> Result<DoctorReport> {
    checked_report(root, resolved(root, selection)).await
}

/// Offer each available repair, make the confirmed ones, then check again.
/// Fails if a repair failed or problems remain.
pub async fn repair(root: &Path, selection: Selection, yes: bool) -> Result<()> {
    let target = resolved(root, selection);
    let checked = checked_report(root, target.clone()).await?;
    // Repairs that reach the gateway reach the one checked: its SSH
    // endpoint, or `None` for the local gateway. A gateway that could not
    // be resolved was never reached, so it offers no gateway repairs.
    let remote = match &target {
        Ok(Some(target)) => target.remote().map(str::to_owned),
        Ok(None) | Err(_) => None,
    };
    print(&checked);
    let repairs = &checked.repairs;
    println!();
    if repairs.is_empty() {
        println!("No repairs are available; follow the steps above.");
    }
    let mut failures = 0;
    for repair in repairs {
        if !yes && !confirm(&format!("Repair: {repair}?"))? {
            println!("  skipped");
            continue;
        }
        match a206_runtime::doctor::repair(root, remote.clone(), repair).await {
            Ok(()) => println!("  done: {repair}"),
            Err(error) => {
                failures += 1;
                tracing::warn!(
                    error = &error as &dyn std::error::Error,
                    "doctor repair failed"
                );
                println!("  failed: {repair}");
                println!("  cause: {:#}", anyhow::Error::new(error));
            }
        }
    }
    if repairs.is_empty() {
        return finish(&checked, 0);
    }
    println!();
    println!("Health checks after repair:");
    let report = checked_report(root, target).await?;
    print(&report);
    finish(&report, failures)
}

fn finish(report: &DoctorReport, failures: usize) -> Result<()> {
    if failures > 0 {
        bail!("{failures} repair(s) failed");
    }
    if report.health() == Health::Problem {
        bail!("health checks found problems to fix");
    }
    Ok(())
}

pub async fn run(root: &Path, selection: Selection, toml: bool) -> Result<()> {
    let report = report(root, selection).await?;
    if toml {
        print!("{}", toml::to_string_pretty(&report)?);
    } else {
        print(&report);
    }
    if report.health() == Health::Problem {
        bail!("health checks found problems to fix");
    }
    Ok(())
}
