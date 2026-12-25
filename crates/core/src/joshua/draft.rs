//! What a form for a Joshua instance holds while it is written, and what
//! must be right before it can be saved.
use super::{
    DEFAULT_JOSHUA_MODELS_DIR, DEFAULT_JOSHUA_PORT, JoshuaApi, JoshuaBackend, JoshuaExposure,
    JoshuaExposureTls, JoshuaFlag, JoshuaHost, JoshuaInstanceConfig, JoshuaInstanceState,
    JoshuaServeOptions, MIN_JOSHUA_PORT,
};
use crate::Id;

/// The compute devices a form offers for `--device`, "" being the engine's
/// own choice.
pub const DEVICES: &[(&str, &str)] = &[
    ("", "Engine default"),
    ("auto", "Auto"),
    ("cpu", "CPU"),
    ("metal", "Metal"),
    ("cuda", "CUDA"),
    ("vulkan", "Vulkan"),
    ("opencl", "OpenCL"),
    ("sycl", "SYCL"),
];

/// Where a form offers to keep a MoE model's experts
/// (`--expert-placement`).
pub const EXPERT_PLACEMENTS: &[(&str, &str)] = &[
    ("auto", "Auto"),
    ("device", "Device (GPU)"),
    ("host", "Host (RAM, default)"),
];

/// Where a new exposure listens unless the user says otherwise.
pub const DEFAULT_LISTEN: &str = "0.0.0.0:11500";

/// What runs an instance's engine.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Runs {
    /// The gateway itself, with the engine built into Agent 206.
    Embedded,
    /// A `joshua` of its own on the gateway's computer.
    #[default]
    Process,
    /// A `joshua` on a computer reached over SSH.
    Remote,
}

/// Why a draft cannot be saved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DraftProblem {
    Name,
    LocalPort,
    SshEndpoint,
    RemotePort,
    ModelsDir,
    ContextLength,
    /// An embedded instance cannot use a vault-credentialed API token.
    EmbeddedCredential,
    /// An embedded instance does not support distributed workers.
    EmbeddedWorkers,
    /// The settings for serving to outside tools cannot be used.
    Exposure,
}

/// Draft state for adding or editing a Joshua instance. Numbers and lists
/// are as the user wrote them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JoshuaDraft {
    pub id: Option<Id>,
    pub name: String,
    pub runs: Runs,
    pub ssh_endpoint: String,
    pub remote_port: String,
    pub local_port: String,
    pub models_dir: String,
    pub device: String,
    pub n_ctx: String,
    pub expert_placement: String,
    pub tool_call_parser: String,
    pub workers: String,
    /// Every other `joshua serve` flag, edited from Joshua's option catalog.
    pub flags: Vec<JoshuaFlag>,
    pub credential: String,
    pub auto_register_provider: bool,
    /// `None` builds the host's recommended backends.
    pub build_backends: Option<Vec<JoshuaBackend>>,
    /// Serving the engine to outside tools (embedded only).
    pub expose: Option<JoshuaExposure>,
}

fn port(written: &str) -> Option<u16> {
    let port = written.trim().parse().ok();
    port.filter(|port| *port >= MIN_JOSHUA_PORT)
}

/// The context window in `written`; `None` when nothing is, and an error
/// when it is no positive number.
pub fn context_window(written: &str) -> Result<Option<u32>, DraftProblem> {
    let written = written.trim();
    if written.is_empty() {
        return Ok(None);
    }
    let tokens = written.parse().ok().filter(|tokens| *tokens > 0);
    tokens.map(Some).ok_or(DraftProblem::ContextLength)
}

/// The first port from the default on that none of `instances` uses.
pub fn next_free_port(instances: &[JoshuaInstanceState]) -> u16 {
    let taken = |port: &u16| instances.iter().any(|i| i.config.local_port == *port);
    (DEFAULT_JOSHUA_PORT..=u16::MAX)
        .find(|port| !taken(port))
        .unwrap_or(DEFAULT_JOSHUA_PORT)
}

/// What is in `written`, unless that is nothing.
fn stated(written: &str) -> Option<String> {
    let written = written.trim();
    (!written.is_empty()).then(|| written.to_owned())
}

impl JoshuaDraft {
    /// A new instance as a form first shows it.
    pub fn new(runs: Runs, local_port: u16) -> Self {
        let name = match runs {
            Runs::Embedded | Runs::Process => "Local Joshua",
            Runs::Remote => "Remote Joshua",
        };
        Self {
            id: None,
            name: name.to_owned(),
            runs,
            ssh_endpoint: String::new(),
            remote_port: DEFAULT_JOSHUA_PORT.to_string(),
            local_port: local_port.to_string(),
            models_dir: DEFAULT_JOSHUA_MODELS_DIR.to_owned(),
            device: String::new(),
            n_ctx: String::new(),
            expert_placement: "host".to_owned(),
            tool_call_parser: String::new(),
            workers: String::new(),
            flags: Vec::new(),
            credential: String::new(),
            auto_register_provider: true,
            build_backends: None,
            expose: None,
        }
    }

    pub fn from_config(config: &JoshuaInstanceConfig) -> Self {
        let (runs, ssh_endpoint, remote_port) = match &config.host {
            JoshuaHost::Local if config.embedded => {
                (Runs::Embedded, String::new(), DEFAULT_JOSHUA_PORT)
            }
            JoshuaHost::Local => (Runs::Process, String::new(), DEFAULT_JOSHUA_PORT),
            JoshuaHost::Ssh {
                endpoint,
                remote_port,
            } => (Runs::Remote, endpoint.clone(), *remote_port),
        };
        let options = &config.options;
        Self {
            id: Some(config.id),
            name: config.name.clone(),
            runs,
            ssh_endpoint,
            remote_port: remote_port.to_string(),
            local_port: config.local_port.to_string(),
            models_dir: config.models_dir.clone(),
            device: options.device.clone().unwrap_or_default(),
            n_ctx: options.n_ctx.map(|n| n.to_string()).unwrap_or_default(),
            // A missing placement is the default, host, shown as chosen so
            // saving states it; the CLI's aliases (`gpu`, `vram`, `cpu`,
            // `ram`) map to the options the picker offers.
            expert_placement: match options.expert_placement.as_deref().map(str::trim) {
                Some("gpu" | "vram") => "device".to_owned(),
                Some("cpu" | "ram") | None => "host".to_owned(),
                Some(placement) => placement.to_owned(),
            },
            tool_call_parser: options.tool_call_parser.clone().unwrap_or_default(),
            workers: options.workers.join(", "),
            flags: options.flag_list().to_vec(),
            credential: config.credential.clone().unwrap_or_default(),
            auto_register_provider: config.auto_register_provider,
            build_backends: config.build_backends.clone(),
            expose: config.expose.clone(),
        }
    }

    /// The instance the draft describes, or the first thing wrong with it.
    pub fn validate(&self) -> Result<JoshuaInstanceConfig, DraftProblem> {
        let name = stated(&self.name).ok_or(DraftProblem::Name)?;
        let local_port = port(&self.local_port).ok_or(DraftProblem::LocalPort)?;
        let models_dir = stated(&self.models_dir)
            .filter(|dir| !dir.contains(".."))
            .ok_or(DraftProblem::ModelsDir)?;
        let host = match self.runs {
            Runs::Remote => JoshuaHost::Ssh {
                endpoint: stated(&self.ssh_endpoint).ok_or(DraftProblem::SshEndpoint)?,
                remote_port: port(&self.remote_port).ok_or(DraftProblem::RemotePort)?,
            },
            Runs::Embedded | Runs::Process => JoshuaHost::Local,
        };
        let n_ctx = context_window(&self.n_ctx)?;
        let workers: Vec<String> = self.workers.split(',').filter_map(stated).collect();
        let credential = stated(&self.credential);
        let embedded = self.runs == Runs::Embedded;
        // The engine runs inside the gateway: there is no vault-brokered
        // token to hand it, and no distributed workers.
        if embedded && credential.is_some() {
            return Err(DraftProblem::EmbeddedCredential);
        }
        if embedded && !workers.is_empty() {
            return Err(DraftProblem::EmbeddedWorkers);
        }
        if let Some(expose) = &self.expose
            && (!embedded || expose.validate().is_err())
        {
            return Err(DraftProblem::Exposure);
        }
        Ok(JoshuaInstanceConfig {
            id: self.id.unwrap_or_else(Id::new_v4),
            name,
            host,
            embedded,
            local_port,
            models_dir,
            options: JoshuaServeOptions {
                device: stated(&self.device),
                n_ctx,
                expert_placement: stated(&self.expert_placement),
                tool_call_parser: stated(&self.tool_call_parser),
                workers,
                flags: Some(self.flags.clone()),
            },
            credential,
            auto_register_provider: self.auto_register_provider,
            build_backends: self.build_backends.clone(),
            expose: self.expose.clone(),
        })
    }
}

/// The serving to outside tools that a form's fields describe.
pub fn exposure(
    listen: &str,
    names: &str,
    apis: &[JoshuaApi],
    credential: &str,
    tls: JoshuaExposureTls,
) -> JoshuaExposure {
    JoshuaExposure {
        listen: listen.trim().to_owned(),
        names: names.split([',', ' ']).filter_map(stated).collect(),
        // In the order Joshua lists them, whatever order they were ticked in.
        apis: JoshuaApi::ALL
            .into_iter()
            .filter(|api| apis.contains(api))
            .collect(),
        credential: credential.trim().to_owned(),
        tls: match tls {
            JoshuaExposureTls::Files { cert, key } => JoshuaExposureTls::Files {
                cert: cert.trim().to_owned(),
                key: key.trim().to_owned(),
            },
            tls => tls,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instance_draft_validation_checks_required_fields_and_ports() {
        let mut draft = JoshuaDraft::new(Runs::Process, DEFAULT_JOSHUA_PORT);
        assert!(draft.validate().is_ok());

        draft.name = "  ".into();
        assert_eq!(draft.validate(), Err(DraftProblem::Name));
        draft.name = "Workstation".into();

        draft.local_port = "1024".into();
        assert_eq!(draft.validate(), Err(DraftProblem::LocalPort));
        draft.local_port = "8331".into();

        draft.models_dir = "~/models/../etc".into();
        assert_eq!(draft.validate(), Err(DraftProblem::ModelsDir));
        draft.models_dir = "~/models".into();

        draft.runs = Runs::Remote;
        assert_eq!(draft.validate(), Err(DraftProblem::SshEndpoint));
        draft.ssh_endpoint = "ssh://me@gpu-box".into();
        draft.remote_port = "80".into();
        assert_eq!(draft.validate(), Err(DraftProblem::RemotePort));
        draft.remote_port = "8331".into();

        let cfg = draft.validate().unwrap();
        assert!(matches!(
            cfg.host,
            JoshuaHost::Ssh {
                remote_port: 8331,
                ..
            }
        ));
    }

    #[test]
    fn an_embedded_draft_carries_no_token_or_workers() {
        let mut draft = JoshuaDraft::new(Runs::Process, DEFAULT_JOSHUA_PORT);
        assert!(!draft.validate().unwrap().embedded, "process by default");
        draft.runs = Runs::Embedded;
        let config = draft.validate().unwrap();
        assert!(config.embedded);
        assert_eq!(JoshuaDraft::from_config(&config).runs, Runs::Embedded);

        // A vault-credentialed token cannot be handed to an in-process server.
        draft.credential = "joshua-token".into();
        assert_eq!(draft.validate(), Err(DraftProblem::EmbeddedCredential));
        draft.credential.clear();

        // Distributed workers belong to a spawned server.
        draft.workers = "10.0.0.2:9000".into();
        assert_eq!(draft.validate(), Err(DraftProblem::EmbeddedWorkers));
        draft.workers.clear();
        assert!(draft.validate().is_ok());
    }

    #[test]
    fn instance_draft_passes_expert_placement() {
        let mut draft = JoshuaDraft::new(Runs::Process, DEFAULT_JOSHUA_PORT);
        assert_eq!(
            draft
                .validate()
                .unwrap()
                .options
                .expert_placement
                .as_deref(),
            Some("host")
        );
        draft.expert_placement = " auto ".into();
        assert_eq!(
            draft
                .validate()
                .unwrap()
                .options
                .expert_placement
                .as_deref(),
            Some("auto")
        );
        draft.expert_placement = "host".into();
        let config = draft.validate().unwrap();
        assert_eq!(config.options.expert_placement.as_deref(), Some("host"));
        assert_eq!(JoshuaDraft::from_config(&config).expert_placement, "host");
        // Aliases the CLI stores verbatim open on the option they mean, so
        // tabbing past the picker keeps them.
        for (stored, shown) in [
            ("gpu", "device"),
            (" vram ", "device"),
            ("cpu", "host"),
            ("ram", "host"),
        ] {
            let mut config = config.clone();
            config.options.expert_placement = Some(stored.into());
            assert_eq!(JoshuaDraft::from_config(&config).expert_placement, shown);
        }
        let mut config = config;
        config.options.expert_placement = None;
        assert_eq!(JoshuaDraft::from_config(&config).expert_placement, "host");
    }

    #[test]
    fn a_context_window_is_empty_or_positive_values() {
        assert_eq!(context_window("  "), Ok(None));
        assert_eq!(context_window("16384"), Ok(Some(16384)));
        assert_eq!(context_window(" 32768 "), Ok(Some(32768)));
        for invalid in ["0", "-1", "many", "1.5"] {
            assert_eq!(
                context_window(invalid),
                Err(DraftProblem::ContextLength),
                "{invalid}"
            );
        }
    }

    #[test]
    fn the_fields_make_the_exposure_they_show() {
        let made = exposure(
            " 0.0.0.0:11500 ",
            " box.local, 192.168.1.20 ",
            &[JoshuaApi::Ollama, JoshuaApi::OpenAi],
            " tools ",
            JoshuaExposureTls::Files {
                cert: " /c.pem ".into(),
                key: "/k.pem".into(),
            },
        );
        assert_eq!(made.listen, "0.0.0.0:11500");
        assert_eq!(made.apis, [JoshuaApi::OpenAi, JoshuaApi::Ollama]);
        assert_eq!(made.credential, "tools");
        assert_eq!(
            made.tls,
            JoshuaExposureTls::Files {
                cert: "/c.pem".into(),
                key: "/k.pem".into()
            }
        );
        assert_eq!(made.names, ["box.local", "192.168.1.20"]);
        assert_eq!(made.origin().unwrap(), "https://box.local:11500");
        let plain = exposure(
            "0.0.0.0:1",
            "box.local",
            &[JoshuaApi::OpenAi],
            "k",
            JoshuaExposureTls::Off,
        );
        assert!(plain.validate().is_err());
    }

    #[test]
    fn a_new_instance_gets_a_port_no_other_uses() {
        assert_eq!(next_free_port(&[]), DEFAULT_JOSHUA_PORT);
        let on = |port| {
            let config = JoshuaDraft::new(Runs::Process, port).validate();
            JoshuaInstanceState::new(config.unwrap())
        };
        let taken = [on(DEFAULT_JOSHUA_PORT + 1), on(DEFAULT_JOSHUA_PORT)];
        assert_eq!(next_free_port(&taken), DEFAULT_JOSHUA_PORT + 2);
    }
}
