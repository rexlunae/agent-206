//! Joshua: an engine inside the gateway that runs and lets other programs
//! in, one on another computer whose build is old, and one that is not
//! installed. The options are the real engine's.
use super::{id, name};
use a206_core::joshua::draft::{JoshuaDraft, Runs, exposure};
use a206_core::{
    Command, DEFAULT_JOSHUA_PORT, Download, DownloadState, HubGgufFile, HubModelSummary, JoshuaApi,
    JoshuaBackend, JoshuaExposed, JoshuaExposureTls, JoshuaHostBackends, JoshuaInstanceState,
    JoshuaModelInfo, JoshuaRunState, ModelKey, Reply,
};

fn digest() -> String {
    format!("{0}{0}", id().simple())
}

fn on_disk(name: &str, quantization: &str, size: u64) -> JoshuaModelInfo {
    JoshuaModelInfo {
        id: name.to_owned(),
        path: Some(format!("{name}/{name}.gguf")),
        size_bytes: Some(size),
        quantization: Some(quantization.to_owned()),
        loaded: false,
        n_ctx: None,
        max_context_length: Some(1 << 17),
        backend: None,
        in_flight: None,
        max_concurrency: None,
    }
}

fn new(
    runs: Runs,
    port: u16,
    change: impl FnOnce(&mut JoshuaDraft),
) -> Result<JoshuaInstanceState, a206_core::joshua::draft::DraftProblem> {
    let mut draft = JoshuaDraft::new(runs, port);
    change(&mut draft);
    Ok(JoshuaInstanceState::new(draft.validate()?))
}

/// The engines; `model` is loaded on the first, which Chat offers.
pub fn engines(model: &ModelKey) -> Vec<JoshuaInstanceState> {
    let here = new(Runs::Embedded, DEFAULT_JOSHUA_PORT, |draft| {
        draft.name = "Workstation".to_owned();
        draft.expose = Some(exposure(
            "0.0.0.0:11500",
            "workstation.local",
            &JoshuaApi::COMPATIBLE,
            "outside-tools",
            JoshuaExposureTls::Generated,
        ));
    });
    let mut here = here.unwrap_or_else(super::broken);
    here.run_state = JoshuaRunState::Running {
        managed: true,
        pid: None,
        version: None,
    };
    here.exposed = here.config.expose.as_ref().and_then(|expose| {
        let bytes = id().into_bytes().into_iter().chain(id().into_bytes());
        let print: Vec<String> = bytes.map(|byte| format!("{byte:02X}")).collect();
        Some(JoshuaExposed {
            url: expose.origin().ok()?,
            fingerprint: Some(print.join(":")),
        })
    });
    here.provider_id = Some(model.provider);
    here.models = vec![
        on_disk(&name("model"), "Q8_0", 9 << 30),
        JoshuaModelInfo {
            loaded: true,
            n_ctx: Some(1 << 14),
            backend: Some(JoshuaBackend::Cuda.feature().to_owned()),
            in_flight: Some(1),
            max_concurrency: Some(4),
            ..on_disk(&model.model, "Q4_K_M", 5 << 30)
        },
    ];
    let there = new(Runs::Remote, DEFAULT_JOSHUA_PORT + 1, |draft| {
        draft.name = "GPU box".to_owned();
        draft.ssh_endpoint = "ssh://me@gpu-box".to_owned();
    });
    let mut there = there.unwrap_or_else(super::broken);
    there.installed_version = Some("joshua 0.1.0".to_owned());
    there.installed_backends = Some(Vec::new());
    there.host_backends = Some(JoshuaHostBackends {
        ready: vec![JoshuaBackend::Cuda],
        missing_toolkit: Vec::new(),
    });
    there.models = vec![on_disk(&name("model"), "Q6_K", 21 << 30)];
    let bare = new(Runs::Process, DEFAULT_JOSHUA_PORT + 2, |draft| {
        draft.name = "Second engine".to_owned();
        draft.models_dir = "~/more-models".to_owned();
    });
    vec![here, there, bare.unwrap_or_else(super::broken)]
}

/// A model on its way into the first of `engines`.
pub fn download(engines: &[JoshuaInstanceState]) -> Download {
    let name = format!("{}.gguf", name("model"));
    Download {
        id: id(),
        source: "https://huggingface.co".to_owned(),
        name,
        received: 3 << 30,
        total: Some(8 << 30),
        state: DownloadState::Running,
        error: None,
        sha256: Some(digest()),
        failure: None,
        joshua_instance: engines.first().map(|engine| engine.config.id),
        group: None,
        resumable: true,
        transport: a206_core::DownloadTransport::Http,
        peers: None,
    }
}

pub fn answers() -> impl Fn(&Command) -> Option<Reply> {
    let model = name("model");
    let file = |quantization: &str, size, sha256| {
        let path = format!("{model}-{quantization}.gguf");
        HubGgufFile {
            download_url: format!("https://huggingface.co/{path}"),
            path,
            size_bytes: size,
            quantization: Some(quantization.to_owned()),
            sha256,
            source: a206_core::ModelSource::HuggingFace,
            split: None,
        }
    };
    let files = vec![
        file("Q4_K_M", 5 << 30, Some(digest())),
        file("Q6_K", 7 << 30, Some(digest())),
        file("Q8_0", 9 << 30, None),
    ];
    let found: Vec<HubModelSummary> = (1..=4u64)
        .map(|n| HubModelSummary {
            repo_id: format!("{}/{}-GGUF", name("lab"), name("model")),
            downloads: 1_300_000 / (n * n),
            likes: 2_400 / n,
            tags: Vec::new(),
            source: a206_core::ModelSource::HuggingFace,
            seeders: None,
            total_size_bytes: None,
        })
        .collect();
    let openface_found: Vec<HubModelSummary> = (1..=3u64)
        .map(|n| HubModelSummary {
            repo_id: format!("{}/{}-GGUF", name("open"), name("weights")),
            downloads: 0,
            likes: 0,
            tags: vec!["gguf".to_owned()],
            source: a206_core::ModelSource::OpenFace,
            seeders: Some(64 / n),
            total_size_bytes: Some((12 << 30) * n),
        })
        .collect();
    let mirrors = vec![
        a206_core::OpenFaceMirror {
            id: "mirror-us-il".to_owned(),
            name: "OpenFace Mirror (US Chicago)".to_owned(),
            region: "us-central-il".to_owned(),
            url: "https://us.mirror.openface.co".to_owned(),
            primary: false,
        },
        a206_core::OpenFaceMirror {
            id: "primary-eu-fi".to_owned(),
            name: "OpenFace Primary (Helsinki)".to_owned(),
            region: "eu-north-fi".to_owned(),
            url: "https://openface.co".to_owned(),
            primary: true,
        },
    ];
    move |command| match command {
        Command::JoshuaOptions => Some(Reply::JoshuaOptions(Box::new(
            a206_runtime::joshua::option_catalog(),
        ))),
        Command::ListOpenFaceMirrors => Some(Reply::OpenFaceMirrors(mirrors.clone())),
        Command::SearchModelHub { .. } => Some(Reply::HubModels(found.clone())),
        Command::SearchModelSource {
            source: a206_core::ModelSource::OpenFace,
            ..
        } => Some(Reply::HubModels(openface_found.clone())),
        Command::SearchModelSource { .. } => Some(Reply::HubModels(found.clone())),
        Command::ListHubModelFiles { .. } | Command::ListModelSourceFiles { .. } => {
            Some(Reply::HubFiles(files.clone()))
        }
        _ => None,
    }
}
