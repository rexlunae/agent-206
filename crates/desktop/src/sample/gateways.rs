//! The profile of the sample's window: this computer, a lab machine where an
//! agent waits, and one that cannot be reached.
use super::{id, name};
use crate::gateways::{SampleProfile, SharedProfile};
use a206_core::doctor::{Check, DoctorReport, Finding, Repair};
use a206_core::others::{Entry, Seen};
use a206_core::{GatewayConnection, GatewayPhase, GatewayReport, GatewayTarget, HostKey};
use a206_runtime::others::OtherGateways;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

/// A fingerprint as OpenSSH shows one.
pub fn fingerprint() -> String {
    let (one, two) = (id().simple().to_string(), id().simple().to_string());
    format!("SHA256:{one}{}", &two[..11])
}

/// Where the gateway keeps its state.
pub const DATA_DIR: &str = "/home/me/.agent206";

/// What the gateway says about itself: it runs this build.
pub fn report(runs: usize) -> GatewayReport {
    let info = serde_json::from_value(serde_json::json!({
        "pid": std::process::id(),
        "version": env!("CARGO_PKG_VERSION"),
        "protocol": 1,
        "uptime_seconds": 7_260,
        "data_dir": DATA_DIR,
        "active_runs": runs,
        "active_downloads": 1,
        "accepting_work": true,
        "vault_paired": true,
        "build": a206_core::BUILD_ID,
        "tool_defaults": true,
        "model_sources": true,
        "pushes": true,
    }))
    .unwrap_or_else(super::broken);
    GatewayReport::new("Local".to_owned(), GatewayPhase::Running, Some(info), None)
}

fn check(finding: Finding) -> Check {
    Check {
        health: finding.health(),
        finding,
        error: None,
    }
}

pub fn profile() -> SharedProfile {
    let ssh = |host: &str| GatewayTarget::Ssh {
        endpoint: format!("ssh://me@{host}"),
    };
    let mut connection = GatewayConnection::new(GatewayTarget::Local);
    connection.name = Some("home".to_owned());
    let gateways = [("lab", "lab.example.net"), ("attic", "attic.example.net")];
    connection.gateways = gateways
        .map(|(name, host)| (name.to_owned(), ssh(host)))
        .into();
    let entry = |title: &str, asks: &str| Entry {
        thread: id(),
        title: title.to_owned(),
        asks: asks.to_owned(),
    };
    let waits = entry("Nightly benchmark", "1 approval");
    let lab = Seen {
        identity: Some(id()),
        running: vec![waits.clone(), entry("Index the papers", "")],
        waiting: vec![waits],
        tickets: 2,
    };
    let path = PathBuf::from("/home/me/.agent206");
    let health = DoctorReport {
        checks: vec![
            check(Finding::ProfileOpen {
                path: path.clone(),
                mode: 0o755,
            }),
            check(Finding::GatewayRunning {
                target: "local".to_owned(),
                version: name("version"),
            }),
            check(Finding::VaultUnlocked),
            check(Finding::TotpNotEnrolled),
        ],
        repairs: vec![Repair::RestrictProfile { path, mode: 0o755 }],
    };
    let key = |algorithm: &str| HostKey {
        algorithm: algorithm.to_owned(),
        fingerprint: fingerprint(),
        entry: String::new(),
    };
    Rc::new(RefCell::new(SampleProfile {
        connection: Some(connection),
        elsewhere: [("lab".to_owned(), lab)].into(),
        keys: vec![key("ED25519"), key("RSA")],
        trusted: Vec::new(),
        held: None,
        version: name("agent206"),
        health,
        others: OtherGateways::new(),
    }))
}
