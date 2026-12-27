//! The Antigravity compatibility router served from a real in-process gateway
//! (GW-030–GW-035): conversations, read-only inspection, streamed sidecar
//! logs, and the refusals that guard them. Every identifier, title, token and
//! model is generated at runtime.
mod support;

use a206_antigravity_compat::{
    CatalogModel, CompatBackend, CompatConfig, EndStreamEnvelope, EnvelopeDecoder, EnvelopeFrame,
    encode_frame,
};
use a206_core::*;
use a206_runtime::{
    gateway::Gateway,
    web::compat::{Commands, GatewayCompatBackend, router},
};
use axum::{
    Router,
    body::Body,
    http::{Method, Request, StatusCode},
};
use futures_util::StreamExt;
use serde_json::{Value, json};
use std::{net::SocketAddr, time::Duration};
use support::*;
use tower::ServiceExt;

const CONVERSATIONS: &str = "/product.v1.ConversationService";
const LANGUAGE_SERVER: &str = "/exa.language_server_pb.LanguageServerService";

struct Rig {
    router: Router,
    gateway: Gateway,
    root: tempfile::TempDir,
    token: String,
    host: String,
}
fn rig() -> Rig {
    let root = tempfile::tempdir().unwrap();
    let gateway = Gateway::open(root.path()).unwrap();
    // The router checks the Host header; nothing listens on this port.
    let port = 20_000 + (uuid::Uuid::new_v4().as_u128() % 20_000) as u16;
    let token = nonce();
    let backend = GatewayCompatBackend::new(gateway.clone(), root.path().to_path_buf())
        .with_start_grace(Duration::from_millis(200))
        .with_follow_interval(Duration::from_millis(10));
    let config =
        CompatConfig::loopback(SocketAddr::from(([127, 0, 0, 1], port)), token.clone()).unwrap();
    Rig {
        router: router(backend, config).unwrap(),
        gateway,
        root,
        token,
        host: format!("127.0.0.1:{port}"),
    }
}
impl Rig {
    fn request(
        &self,
        method: Method,
        path: &str,
        content_type: &str,
        body: Vec<u8>,
    ) -> Request<Body> {
        Request::builder()
            .method(method)
            .uri(path)
            .header("host", &self.host)
            .header("content-type", content_type)
            .header("x-antigravity-csrf-token", &self.token)
            .body(Body::from(body))
            .unwrap()
    }
    async fn call(&self, request: Request<Body>) -> (StatusCode, Value) {
        let response = self.router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }
    async fn post(&self, path: &str, body: Value) -> (StatusCode, Value) {
        self.call(self.request(
            Method::POST,
            path,
            "application/json",
            body.to_string().into_bytes(),
        ))
        .await
    }
    async fn ok(&self, path: &str, body: Value) -> Value {
        let (status, value) = self.post(path, body).await;
        assert_eq!(status, StatusCode::OK, "{path}: {value}");
        value
    }
    async fn refused(&self, path: &str, body: Value) -> String {
        let (status, value) = self.post(path, body).await;
        assert_ne!(
            status,
            StatusCode::OK,
            "{path} unexpectedly succeeded: {value}"
        );
        value["code"].as_str().unwrap_or_default().to_owned()
    }
    async fn run(&self, command: Command) -> Reply {
        request(&self.gateway, command).await
    }
    async fn conversation(&self, id: &str) -> Value {
        self.ok(
            &format!("{CONVERSATIONS}/GetConversation"),
            json!({"conversation_id": id}),
        )
        .await
    }
    /// A one-frame Connect request to a streaming endpoint.
    fn stream_request(&self, body: Value) -> Request<Body> {
        let frame = encode_frame(0, body.to_string().as_bytes(), 1 << 20).unwrap();
        self.request(
            Method::POST,
            &format!("{LANGUAGE_SERVER}/GetSidecarLogs"),
            "application/connect+json",
            frame,
        )
    }
    async fn save_joshua(&self, id: Id, name: &str) {
        let port = 20_000 + (id.as_u128() % 20_000) as u16;
        let reply = self
            .run(Command::SaveJoshuaInstance {
                config: JoshuaInstanceConfig {
                    id,
                    name: name.to_owned(),
                    host: JoshuaHost::Local,
                    embedded: false,
                    local_port: port,
                    models_dir: self
                        .root
                        .path()
                        .join(nonce())
                        .to_string_lossy()
                        .into_owned(),
                    options: JoshuaServeOptions::default(),
                    credential: None,
                    auto_register_provider: false,
                    build_backends: None,
                    expose: None,
                },
            })
            .await;
        assert!(matches!(reply, Reply::JoshuaInstance(_)), "{reply:?}");
    }
}
fn ids(value: &Value, field: &str) -> Vec<String> {
    value[field]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["id"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn healthz_reports_readiness_without_internals() {
    let rig = rig();
    let (status, body) = rig
        .call(rig.request(Method::GET, "/healthz", "application/json", vec![]))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "ok");
    // A fresh gateway has no broker-verified vault pairing, so it is not ready.
    assert_eq!(body["gateway_ready"], false);
    assert!(!body["version"].as_str().unwrap().is_empty());
    assert_eq!(body.as_object().unwrap().len(), 3, "{body}");
}

#[derive(Clone)]
struct FixedGatewayInfo {
    accepting_work: Option<bool>,
    vault_paired: Option<bool>,
}
impl Commands for FixedGatewayInfo {
    async fn call(&self, command: Command) -> Result<Reply, ErrorReport> {
        match command {
            Command::GatewayStatus => Ok(Reply::Gateway(GatewayInfo {
                pid: 1,
                version: env!("CARGO_PKG_VERSION").into(),
                protocol: a206_protocol::VERSION,
                uptime_seconds: 1,
                data_dir: String::new(),
                active_runs: 0,
                active_downloads: 0,
                accepting_work: self.accepting_work,
                vault_paired: self.vault_paired,
                tool_defaults: true,
                build: None,
                active_background: 0,
                identity: None,
                model_sources: true,
                executable_replaced: false,
                pushes: false,
            })),
            other => panic!("unexpected {}", other.name()),
        }
    }
}

#[tokio::test]
async fn healthz_requires_open_admission_and_verified_vault_pairing() {
    let root = tempfile::tempdir().unwrap();
    for (accepting_work, vault_paired, expected) in [
        (Some(true), Some(true), true),
        (Some(true), Some(false), false),
        (Some(true), None, false),
        (Some(false), Some(true), false),
        (None, Some(true), false),
    ] {
        let backend = GatewayCompatBackend::new(
            FixedGatewayInfo {
                accepting_work,
                vault_paired,
            },
            root.path().to_path_buf(),
        );
        let status = backend.health().await.unwrap();
        assert_eq!(
            status.gateway_ready, expected,
            "accepting_work={accepting_work:?} vault_paired={vault_paired:?}"
        );
    }
}

#[tokio::test]
async fn conversations_are_created_listed_filtered_updated_and_deleted() {
    let rig = rig();
    let tag = nonce();
    let group = nonce();
    let titles: Vec<String> = (0..3).map(|_| nonce()).collect();
    let mut created = Vec::new();
    for title in &titles {
        let response = rig
            .ok(
                &format!("{CONVERSATIONS}/CreateConversation"),
                json!({"title": title, "tags": [tag], "groupId": group}),
            )
            .await;
        assert_eq!(response["state"], "active");
        created.push(response["conversation_id"].as_str().unwrap().to_owned());
    }
    let other = rig
        .ok(
            &format!("{CONVERSATIONS}/CreateConversation"),
            json!({"title": nonce()}),
        )
        .await["conversation_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Created conversations are chat mode and carry the requested annotations.
    let first = rig.conversation(&created[0]).await;
    assert_eq!(first["title"], titles[0]);
    assert_eq!(first["tags"], json!([tag]));
    assert_eq!(first["group_id"], group.as_str());
    assert_eq!(first["run_state"], "RUN_STATE_IDLE");
    let Reply::Snapshot(snapshot) = rig.run(Command::Snapshot).await else {
        panic!("no snapshot");
    };
    let thread = snapshot.thread(created[0].parse().unwrap()).unwrap();
    assert_eq!(thread.mode, Mode::Chat);
    assert!(thread.subagent_models.is_empty());

    // Pagination by token, filters by tag and group.
    let list = format!("{CONVERSATIONS}/ListConversations");
    let page_one = rig.ok(&list, json!({"page_size": 2, "tag": tag})).await;
    assert_eq!(page_one["conversations"].as_array().unwrap().len(), 2);
    assert_eq!(page_one["total_size"], 3);
    let token = page_one["next_page_token"].as_str().unwrap();
    let page_two = rig
        .ok(
            &list,
            json!({"page_size": 2, "tag": tag, "page_token": token}),
        )
        .await;
    assert_eq!(page_two["conversations"].as_array().unwrap().len(), 1);
    assert!(page_two.get("next_page_token").is_none());
    let mut seen = ids(&page_one, "conversations");
    seen.extend(ids(&page_two, "conversations"));
    seen.sort();
    let mut expected = created.clone();
    expected.sort();
    assert_eq!(seen, expected);
    let by_group = rig.ok(&list, json!({"group_id": group})).await;
    assert_eq!(by_group["total_size"], 3);
    let everything = rig.ok(&list, json!({})).await;
    assert!(ids(&everything, "conversations").contains(&other));

    // Updates: archive, star, retag, move group, then clear it with a mask.
    let update = format!("{CONVERSATIONS}/UpdateConversation");
    let new_tag = nonce();
    let new_group = nonce();
    let updated = rig
        .ok(
            &update,
            json!({"conversation_id": created[0], "archived": true, "starred": true,
                   "tags": [new_tag], "group_id": new_group, "title": "renamed"}),
        )
        .await;
    assert_eq!(updated["state"], "archived");
    assert_eq!(updated["archived"], true);
    assert_eq!(updated["starred"], true);
    assert_eq!(updated["tags"], json!([new_tag]));
    assert_eq!(updated["group_id"], new_group.as_str());
    assert_eq!(updated["title"], "renamed");
    // Archived conversations leave the default listing and return on request.
    let visible = rig.ok(&list, json!({"group_id": new_group})).await;
    assert_eq!(visible["total_size"], 0);
    let with_archived = rig
        .ok(
            &list,
            json!({"group_id": new_group, "include_archived": true}),
        )
        .await;
    assert_eq!(ids(&with_archived, "conversations"), [created[0].clone()]);
    let starred = rig
        .ok(
            &list,
            json!({"starred_only": true, "include_archived": true}),
        )
        .await;
    assert_eq!(ids(&starred, "conversations"), [created[0].clone()]);
    let cleared = rig
        .ok(
            &update,
            json!({"conversation_id": created[0], "group_id": null,
                   "update_mask": ["group_id"]}),
        )
        .await;
    assert!(cleared.get("group_id").is_none(), "{cleared}");
    // The mask left everything else alone.
    assert_eq!(cleared["starred"], true);
    assert_eq!(cleared["title"], "renamed");
    assert_eq!(rig.conversation(&created[0]).await, cleared);

    // Deleting an idle conversation removes it from the gateway.
    rig.ok(
        &format!("{CONVERSATIONS}/DeleteConversation"),
        json!({"conversation_id": created[1]}),
    )
    .await;
    assert_eq!(
        rig.refused(
            &format!("{CONVERSATIONS}/GetConversation"),
            json!({"conversation_id": created[1]})
        )
        .await,
        "not_found"
    );
    // Invalid input reaches the client as an invalid argument.
    assert_eq!(
        rig.refused(
            &format!("{CONVERSATIONS}/GetConversation"),
            json!({"conversation_id": "not-an-id"})
        )
        .await,
        "invalid_argument"
    );
    assert_eq!(
        rig.refused(
            &update,
            json!({"conversation_id": created[2], "tags": [""]})
        )
        .await,
        "invalid_argument"
    );
}

#[tokio::test]
async fn a_conversation_with_a_run_cannot_be_deleted_until_it_ends() {
    let rig = rig();
    let api = ProviderApi::OpenAi;
    let (model, mut requests) = connect(&rig.gateway, api).await;
    let prompt = nonce();
    let created = rig
        .ok(
            &format!("{CONVERSATIONS}/CreateConversation"),
            json!({"prompt": [{"text": prompt}], "model_alias": model.model, "title": nonce()}),
        )
        .await;
    let id = created["conversation_id"].as_str().unwrap().to_owned();

    // The provider received exactly the prompt, from a model the catalog lists.
    let opened = next_request(&mut requests).await;
    assert!(opened.body.to_string().contains(&prompt), "{}", opened.body);
    assert_eq!(opened.body["model"], model.model.as_str());
    assert_eq!(
        rig.conversation(&id).await["run_state"],
        "RUN_STATE_RUNNING"
    );

    // The gateway refuses and the refusal reaches the client with its kind.
    let delete = format!("{CONVERSATIONS}/DeleteConversation");
    let (status, body) = rig.post(&delete, json!({"conversation_id": id})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "already_exists");
    assert!(
        body["message"]
            .as_str()
            .unwrap()
            .contains("cancel the active run"),
        "{body}"
    );
    rig.conversation(&id).await;

    // Once the run settles the same request deletes it.
    opened.respond(text_response(api, &nonce())).await;
    let mut state = Value::Null;
    for _ in 0..100 {
        state = rig.conversation(&id).await["run_state"].clone();
        if state != "RUN_STATE_RUNNING" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(state, "RUN_STATE_COMPLETE");
    rig.ok(&delete, json!({"conversation_id": id})).await;
}

#[tokio::test]
async fn models_resolve_only_against_the_live_catalog() {
    let rig = rig();
    let (model, _requests) = connect(&rig.gateway, ProviderApi::OpenAi).await;
    let create = format!("{CONVERSATIONS}/CreateConversation");
    let before = rig.run(Command::Snapshot).await;
    let Reply::Snapshot(before) = before else {
        panic!("no snapshot");
    };
    for unknown in [
        nonce(),
        format!("{}/{}", model.provider, nonce()),
        " ".to_owned(),
    ] {
        let code = rig
            .refused(&create, json!({"title": nonce(), "model_alias": unknown}))
            .await;
        assert!(
            matches!(code.as_str(), "invalid_argument" | "not_found"),
            "{unknown:?}: {code}"
        );
    }
    // A prompt never picks a model for the caller.
    assert_eq!(
        rig.refused(&create, json!({"prompt": nonce()})).await,
        "invalid_argument"
    );
    // Folders are not bound through this API.
    assert_eq!(
        rig.refused(
            &create,
            json!({"workspace_uris": [format!("file:///{}", nonce())]})
        )
        .await,
        "invalid_argument"
    );
    // None of the refusals left a conversation behind.
    let Reply::Snapshot(after) = rig.run(Command::Snapshot).await else {
        panic!("no snapshot");
    };
    assert_eq!(after.threads.len(), before.threads.len());

    for alias in [
        model.model.clone(),
        format!("{}/{}", model.provider, model.model),
    ] {
        let response = rig
            .ok(&create, json!({"title": nonce(), "model_alias": alias}))
            .await;
        let id: Id = response["conversation_id"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        let Reply::Snapshot(snapshot) = rig.run(Command::Snapshot).await else {
            panic!("no snapshot");
        };
        assert_eq!(snapshot.thread(id).unwrap().model.as_ref(), Some(&model));
    }
}

/// A fixed snapshot, for the catalog rules a live provider cannot show.
#[derive(Clone)]
struct Fixed(Snapshot);
impl Commands for Fixed {
    async fn call(&self, command: Command) -> Result<Reply, ErrorReport> {
        match command {
            Command::Snapshot => Ok(Reply::Snapshot(Box::new(self.0.clone()))),
            other => panic!("unexpected {}", other.name()),
        }
    }
}
fn catalog(models: &[&ModelKey], expires_at: u64) -> Catalog {
    Catalog {
        provider: models[0].provider,
        source: nonce(),
        fetched_at: 0,
        expires_at,
        models: models
            .iter()
            .map(|key| ModelInfo {
                key: (*key).clone(),
                name: nonce(),
                context_limit: None,
                output_limit: None,
                input_cost_per_token: None,
                output_cost_per_token: None,
                reasoning: None,
                reasoning_efforts: vec![],
                reasoning_object: false,
                image_input: None,
            })
            .collect(),
        balance: None,
        balance_currency: None,
        token_balance: None,
    }
}
#[tokio::test]
async fn the_model_list_is_the_unexpired_catalogs_and_nothing_else() {
    let live = ModelKey {
        provider: Id::new_v4(),
        model: nonce(),
    };
    let expired = ModelKey {
        provider: Id::new_v4(),
        model: nonce(),
    };
    let rig = rig();
    let Reply::Snapshot(mut snapshot) = rig.run(Command::Snapshot).await else {
        panic!("no snapshot");
    };
    snapshot.catalogs = vec![catalog(&[&live], u64::MAX), catalog(&[&expired], 1)];
    let backend = GatewayCompatBackend::new(Fixed(*snapshot), rig.root.path().to_path_buf());
    let models: Vec<CatalogModel> = backend.list_models().await.unwrap();
    assert_eq!(
        models.iter().map(|model| &model.key).collect::<Vec<_>>(),
        [&live]
    );
    // Nothing is aliased by name: a catalog's own fields are the only names.
    assert!(models.iter().all(|model| model.aliases.is_empty()));
}

#[tokio::test]
async fn plugins_sidecars_events_and_logs_describe_real_gateway_state() {
    let rig = rig();
    let Reply::Snapshot(snapshot) = rig.run(Command::Snapshot).await else {
        panic!("no snapshot");
    };
    assert!(
        !snapshot.plugins.is_empty(),
        "the gateway bundles extensions"
    );

    // Extensions are the gateway's own, with what the user granted.
    let plugins = rig
        .ok(&format!("{LANGUAGE_SERVER}/GetAllPlugins"), json!({}))
        .await;
    let listed = ids(&plugins, "plugins");
    for plugin in &snapshot.plugins {
        assert!(
            listed.contains(&plugin.id),
            "{} missing from {listed:?}",
            plugin.id
        );
    }
    let bundled = plugins["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == snapshot.plugins[0].id.as_str())
        .unwrap();
    assert_eq!(bundled["kind"], "extension");
    assert_eq!(bundled["source"], "bundled");
    assert_eq!(bundled["enabled"], snapshot.plugins[0].enabled);
    assert_eq!(
        bundled["capabilities"].as_array().map_or(0, Vec::len),
        snapshot.plugins[0].granted.len()
    );

    // No MCP servers are configured; naming one is a not-found, not an empty list.
    let refreshed = rig
        .ok(&format!("{LANGUAGE_SERVER}/RefreshMcpServers"), json!({}))
        .await;
    assert_eq!(refreshed["servers"], json!([]));
    assert_eq!(
        rig.refused(
            &format!("{LANGUAGE_SERVER}/RefreshMcpServers"),
            json!({"server_name": nonce()})
        )
        .await,
        "not_found"
    );

    // The gateway and a Joshua instance are sidecars; the instance is stopped.
    let joshua = Id::new_v4();
    let name = nonce();
    rig.save_joshua(joshua, &name).await;
    let sidecars = rig
        .ok(&format!("{LANGUAGE_SERVER}/GetSidecars"), json!({}))
        .await;
    let sidecar_id = format!("joshua:{joshua}");
    let entries = sidecars["sidecars"].as_array().unwrap();
    let gateway = entries
        .iter()
        .find(|s| s["sidecar_id"] == "gateway")
        .unwrap();
    assert_eq!(gateway["status"], "running");
    assert_eq!(gateway["kind"], "managed_process");
    let engine = entries
        .iter()
        .find(|s| s["sidecar_id"] == sidecar_id)
        .unwrap();
    assert_eq!(engine["name"], name.as_str());
    assert_eq!(engine["kind"], "joshua");
    assert_eq!(engine["status"], "stopped");

    // Its journal shows the change that saved it, with a cursor to continue from.
    let events = rig
        .ok(
            &format!("{LANGUAGE_SERVER}/GetSidecarEvents"),
            json!({"sidecar_id": sidecar_id}),
        )
        .await;
    let listed = events["events"].as_array().unwrap();
    assert_eq!(listed.len(), 1, "{events}");
    assert_eq!(listed[0]["event_type"], "joshua_changed");
    let cursor = events["next_cursor"].as_u64().unwrap();
    let after = rig
        .ok(
            &format!("{LANGUAGE_SERVER}/GetSidecarEvents"),
            json!({"sidecar_id": sidecar_id, "since_cursor": cursor.to_string()}),
        )
        .await;
    assert_eq!(after["events"], json!([]));
    assert!(after.get("next_cursor").is_none());

    let files = rig
        .ok(
            &format!("{LANGUAGE_SERVER}/ListSidecarLogFiles"),
            json!({"sidecar_id": sidecar_id}),
        )
        .await;
    let names: Vec<&str> = files["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["journal.log", "deploy.log"]);
    for unknown in [
        "joshua:",
        "mcp:missing",
        "joshua:00000000-0000-0000-0000-000000000000",
    ] {
        assert_eq!(
            rig.refused(
                &format!("{LANGUAGE_SERVER}/GetSidecarEvents"),
                json!({"sidecar_id": unknown})
            )
            .await,
            "not_found"
        );
    }
}

async fn frames(body: Body) -> Vec<EnvelopeFrame> {
    let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
    EnvelopeDecoder::default().feed(&bytes).unwrap()
}
#[tokio::test]
async fn sidecar_logs_stream_as_bounded_connect_envelopes() {
    let rig = rig();
    let joshua = Id::new_v4();
    rig.save_joshua(joshua, &nonce()).await;
    let sidecar_id = format!("joshua:{joshua}");

    let response = rig
        .router
        .clone()
        .oneshot(rig.stream_request(json!({"sidecar_id": sidecar_id})))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()["content-type"],
        "application/connect+json"
    );
    let decoded = frames(response.into_body()).await;
    let (trailer, data) = decoded.split_last().unwrap();
    assert!(trailer.is_end_stream());
    assert_eq!(
        trailer.decode_json::<EndStreamEnvelope>().unwrap().error,
        None
    );
    assert_eq!(data.len(), 1, "{data:?}");
    assert!(data[0].is_data());
    let chunk: Value = data[0].decode_json().unwrap();
    assert_eq!(chunk["sidecar_id"], sidecar_id.as_str());
    assert!(chunk["line"].as_str().unwrap().contains("joshua_changed"));

    // An unknown sidecar and an unknown file end the stream with a structured error.
    for body in [
        json!({"sidecar_id": format!("joshua:{}", Id::new_v4())}),
        json!({"sidecar_id": sidecar_id, "file_name": nonce()}),
    ] {
        let response = rig
            .router
            .clone()
            .oneshot(rig.stream_request(body))
            .await
            .unwrap();
        let frames = frames(response.into_body()).await;
        let trailer = frames.last().unwrap();
        assert!(trailer.is_end_stream());
        let error = trailer
            .decode_json::<EndStreamEnvelope>()
            .unwrap()
            .error
            .expect("an error trailer");
        assert_eq!(error.code.as_str(), "not_found");
    }

    // Following delivers the journal as it grows.
    let response = rig
        .router
        .clone()
        .oneshot(rig.stream_request(json!({"sidecar_id": sidecar_id, "follow": true})))
        .await
        .unwrap();
    let mut body = response.into_body().into_data_stream();
    let mut decoder = EnvelopeDecoder::default();
    let mut lines = Vec::new();
    rig.save_joshua(joshua, &nonce()).await;
    while lines.len() < 2 {
        let bytes = tokio::time::timeout(PATIENCE, body.next())
            .await
            .unwrap_or_else(wait("a followed journal line"))
            .expect("the followed stream ended")
            .unwrap();
        for frame in decoder.feed(&bytes).unwrap() {
            assert!(frame.is_data(), "{frame:?}");
            lines.push(frame.decode_json::<Value>().unwrap()["line"].clone());
        }
    }
    let sequences: Vec<u64> = lines
        .iter()
        .map(|line| {
            line.as_str()
                .unwrap()
                .split(' ')
                .next()
                .unwrap()
                .parse()
                .unwrap()
        })
        .collect();
    assert!(sequences[0] < sequences[1], "{lines:?}");
}

#[tokio::test]
async fn requests_without_the_right_credentials_are_refused_before_the_gateway() {
    let rig = rig();
    let path = format!("{CONVERSATIONS}/CreateConversation");
    let before = rig.run(Command::Snapshot).await;
    let body = json!({"title": nonce()}).to_string().into_bytes();
    let build =
        |host: Option<&str>, token: Option<&str>, content_type: &str, origin: Option<&str>| {
            let mut builder = Request::builder().method(Method::POST).uri(&path);
            if let Some(host) = host {
                builder = builder.header("host", host);
            }
            if let Some(token) = token {
                builder = builder.header("x-antigravity-csrf-token", token);
            }
            if let Some(origin) = origin {
                builder = builder.header("origin", origin);
            }
            builder
                .header("content-type", content_type)
                .body(Body::from(body.clone()))
                .unwrap()
        };
    let good_host = rig.host.as_str();
    let cases = [
        (
            "missing token",
            build(Some(good_host), None, "application/json", None),
            "unauthenticated",
        ),
        (
            "wrong token",
            build(Some(good_host), Some(&nonce()), "application/json", None),
            "unauthenticated",
        ),
        (
            "rebound host",
            build(
                Some("rebound.test"),
                Some(&rig.token),
                "application/json",
                None,
            ),
            "permission_denied",
        ),
        (
            "foreign origin",
            build(
                Some(good_host),
                Some(&rig.token),
                "application/json",
                Some("https://other.test"),
            ),
            "permission_denied",
        ),
        (
            "wrong content type",
            build(Some(good_host), Some(&rig.token), "text/plain", None),
            "invalid_argument",
        ),
    ];
    for (name, request, code) in cases {
        let (status, value) = rig.call(request).await;
        assert!(!status.is_success(), "{name}: {value}");
        assert_eq!(value["code"], code, "{name}: {value}");
    }
    // A bearer is accepted as well, and an unlisted method does not exist.
    let (status, _) = rig
        .call(
            Request::builder()
                .method(Method::POST)
                .uri(format!("{LANGUAGE_SERVER}/GetSidecars"))
                .header("host", good_host)
                .header("content-type", "application/json")
                .header("authorization", format!("Bearer {}", rig.token))
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    for method in [
        "StartSidecar",
        "ApproveRequest",
        "UnlockVault",
        "RestartGateway",
    ] {
        let code = rig
            .refused(&format!("{LANGUAGE_SERVER}/{method}"), json!({}))
            .await;
        assert_eq!(code, "unimplemented", "{method}");
    }
    // Nothing above reached the gateway.
    assert_eq!(rig.run(Command::Snapshot).await, before);
}

#[tokio::test]
async fn a_sealed_environment_is_refused_on_every_request() {
    let rig = rig();
    let id = rig
        .ok(
            &format!("{CONVERSATIONS}/CreateConversation"),
            json!({"title": nonce()}),
        )
        .await["conversation_id"]
        .as_str()
        .unwrap()
        .to_owned();
    std::fs::write(rig.root.path().join(a206_broker::ENVIRONMENT_MARKER), b"").unwrap();
    for (path, body) in [
        (format!("{CONVERSATIONS}/ListConversations"), json!({})),
        (
            format!("{CONVERSATIONS}/GetConversation"),
            json!({"conversation_id": id}),
        ),
        (
            format!("{CONVERSATIONS}/DeleteConversation"),
            json!({"conversation_id": id}),
        ),
        (format!("{LANGUAGE_SERVER}/GetAllPlugins"), json!({})),
        (format!("{LANGUAGE_SERVER}/GetSidecars"), json!({})),
    ] {
        assert_eq!(
            rig.refused(&path, body).await,
            "failed_precondition",
            "{path}"
        );
    }
    let (status, body) = rig
        .call(rig.request(Method::GET, "/healthz", "application/json", vec![]))
        .await;
    assert!(!status.is_success(), "{body}");
    assert_eq!(body["code"], "failed_precondition");
    // The refused delete changed nothing.
    std::fs::remove_file(rig.root.path().join(a206_broker::ENVIRONMENT_MARKER)).unwrap();
    rig.conversation(&id).await;
}

#[derive(Clone)]
struct PauseOnConfigure {
    inner: Gateway,
    created: std::sync::Arc<tokio::sync::Notify>,
    release: std::sync::Arc<tokio::sync::Notify>,
    created_id: std::sync::Arc<std::sync::Mutex<Option<Id>>>,
}
impl Commands for PauseOnConfigure {
    async fn call(&self, command: Command) -> Result<Reply, ErrorReport> {
        let is_create = matches!(command, Command::CreateThread { .. });
        let is_configure = matches!(command, Command::ConfigureThread { .. });
        if is_configure {
            self.release.notified().await;
        }
        let reply = self.inner.call(command).await?;
        if is_create && let Reply::Thread(thread) = &reply {
            *self.created_id.lock().unwrap() = Some(thread.id);
            self.created.notify_waiters();
        }
        Ok(reply)
    }
}

#[tokio::test]
async fn timed_out_create_rolls_back_partial_conversation() {
    let root = tempfile::tempdir().unwrap();
    let gateway = Gateway::open(root.path()).unwrap();
    let (model, _requests) = connect(&gateway, ProviderApi::OpenAi).await;
    let created = std::sync::Arc::new(tokio::sync::Notify::new());
    let release = std::sync::Arc::new(tokio::sync::Notify::new());
    let created_id = std::sync::Arc::new(std::sync::Mutex::new(None));
    let paused = PauseOnConfigure {
        inner: gateway.clone(),
        created: created.clone(),
        release: release.clone(),
        created_id: created_id.clone(),
    };
    let port = 20_000 + (uuid::Uuid::new_v4().as_u128() % 20_000) as u16;
    let token = nonce();
    let host = format!("127.0.0.1:{port}");
    let router = router(
        GatewayCompatBackend::new(paused, root.path().to_path_buf()),
        CompatConfig::loopback(SocketAddr::from(([127, 0, 0, 1], port)), token.clone()).unwrap(),
    )
    .unwrap();

    let req = Request::builder()
        .method(Method::POST)
        .uri(format!("{CONVERSATIONS}/CreateConversation"))
        .header("host", &host)
        .header("content-type", "application/json")
        .header("x-antigravity-csrf-token", &token)
        .header("connect-timeout-ms", "150")
        .body(Body::from(
            json!({"title": nonce(), "model_alias": model.model})
                .to_string()
                .into_bytes(),
        ))
        .unwrap();

    let response = router.oneshot(req).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(status, StatusCode::GATEWAY_TIMEOUT, "{body}");
    assert_eq!(body["code"], "deadline_exceeded", "{body}");

    let partial_id = created_id
        .lock()
        .unwrap()
        .expect("CreateThread committed before timeout");
    // Wait briefly for the spawned rollback task to delete the partial thread.
    let mut removed = false;
    for _ in 0..100 {
        let Reply::Snapshot(snap) = request(&gateway, Command::Snapshot).await else {
            panic!("no snapshot");
        };
        if snap.thread(partial_id).is_none() {
            removed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    release.notify_waiters();
    assert!(
        removed,
        "partial conversation {partial_id} survived timed-out CreateConversation"
    );
}

#[derive(Clone)]
struct LostSendReply {
    inner: Gateway,
    created_id: std::sync::Arc<std::sync::Mutex<Option<Id>>>,
    release_send_error: tokio::sync::watch::Receiver<bool>,
    send_admitted: tokio::sync::watch::Sender<bool>,
    reconcile_seen: tokio::sync::watch::Sender<bool>,
    delete_attempts: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    fail_snapshot_after_send: bool,
    send_error: ErrorReport,
    force_running_snapshot: bool,
}
impl Commands for LostSendReply {
    async fn call(&self, command: Command) -> Result<Reply, ErrorReport> {
        match &command {
            Command::DeleteThread { .. } => {
                self.delete_attempts
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
            Command::Snapshot if *self.send_admitted.borrow() => {
                let result = if self.fail_snapshot_after_send {
                    Err(ErrorReport::new(
                        ErrorKind::Unavailable,
                        "simulated snapshot failure",
                    ))
                } else {
                    self.inner.call(command).await.map(|reply| {
                        if self.force_running_snapshot
                            && let Reply::Snapshot(mut snap) = reply
                        {
                            if let Some(id) = *self.created_id.lock().unwrap()
                                && let Some(thread) =
                                    snap.threads.iter_mut().find(|thread| thread.id == id)
                            {
                                // Simulate persist_with rolling back the terminal
                                // write to the admitted prompt with no thread.error.
                                thread.state = RunState::Running;
                                thread.error = None;
                                thread.messages.retain(|m| m.role == Role::User);
                            }
                            Reply::Snapshot(snap)
                        } else {
                            reply
                        }
                    })
                };
                self.reconcile_seen.send_replace(true);
                return result;
            }
            Command::Send { .. } => {
                // Let the real gateway admit the prompt, call the provider,
                // save the response, and complete the run first.
                let reply = self.inner.call(command).await?;
                assert!(matches!(reply, Reply::Thread(_)), "{reply:?}");
                self.send_admitted.send_replace(true);
                // Wait until the caller releases the simulated error so
                // timeout tests can guarantee Connect timed out first.
                let mut release = self.release_send_error.clone();
                let _released = release.wait_for(|released| *released).await.unwrap();
                return Err(self.send_error.clone());
            }
            _ => {}
        }
        let is_create = matches!(command, Command::CreateThread { .. });
        let reply = self.inner.call(command).await?;
        if is_create && let Reply::Thread(thread) = &reply {
            *self.created_id.lock().unwrap() = Some(thread.id);
        }
        Ok(reply)
    }
}

async fn run_timed_out_lost_send_reply_case(fail_snapshot_after_send: bool) {
    let root = tempfile::tempdir().unwrap();
    let gateway = Gateway::open(root.path()).unwrap();
    let api = ProviderApi::OpenAi;
    let (model, mut requests) = connect(&gateway, api).await;
    let prompt = nonce();
    let answer = nonce();
    let sent_answer = answer.clone();
    let respond_task = tokio::spawn(async move {
        let opened = next_request(&mut requests).await;
        opened.respond(text_response(api, &sent_answer)).await;
    });

    let created_id = std::sync::Arc::new(std::sync::Mutex::new(None));
    let (release_tx, release_rx) = tokio::sync::watch::channel(false);
    let (admitted_tx, mut admitted_rx) = tokio::sync::watch::channel(false);
    let (reconcile_tx, mut reconcile_rx) = tokio::sync::watch::channel(false);
    let delete_attempts = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let wrapper = LostSendReply {
        inner: gateway.clone(),
        created_id: created_id.clone(),
        release_send_error: release_rx,
        send_admitted: admitted_tx,
        reconcile_seen: reconcile_tx,
        delete_attempts: delete_attempts.clone(),
        fail_snapshot_after_send,
        send_error: ErrorReport::new(ErrorKind::Unavailable, "simulated lost send reply"),
        force_running_snapshot: false,
    };

    let port = 20_000 + (uuid::Uuid::new_v4().as_u128() % 20_000) as u16;
    let token = nonce();
    let host = format!("127.0.0.1:{port}");
    let router = router(
        GatewayCompatBackend::new(wrapper, root.path().to_path_buf())
            // Keep start_grace longer than the Connect timeout so the task
            // enters the `tx.closed()` branch instead of returning early.
            .with_start_grace(Duration::from_secs(5)),
        CompatConfig::loopback(SocketAddr::from(([127, 0, 0, 1], port)), token.clone()).unwrap(),
    )
    .unwrap();

    let req = Request::builder()
        .method(Method::POST)
        .uri(format!("{CONVERSATIONS}/CreateConversation"))
        .header("host", &host)
        .header("content-type", "application/json")
        .header("x-antigravity-csrf-token", &token)
        .header("connect-timeout-ms", "200")
        .body(Body::from(
            json!({
                "title": nonce(),
                "model_alias": model.model,
                "prompt": [{"text": prompt}],
            })
            .to_string()
            .into_bytes(),
        ))
        .unwrap();

    let response = router.oneshot(req).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(status, StatusCode::GATEWAY_TIMEOUT, "{body}");
    assert_eq!(body["code"], "deadline_exceeded", "{body}");

    respond_task.await.unwrap();
    tokio::time::timeout(PATIENCE, admitted_rx.wait_for(|admitted| *admitted))
        .await
        .unwrap_or_else(wait("Send to complete in the gateway"))
        .unwrap();

    // Drop the Send reply after admission and wait for rollback reconciliation.
    release_tx.send_replace(true);
    tokio::time::timeout(PATIENCE, reconcile_rx.wait_for(|seen| *seen))
        .await
        .unwrap_or_else(wait("rollback reconciliation snapshot"))
        .unwrap();

    let id = created_id
        .lock()
        .unwrap()
        .expect("CreateThread committed before timeout");
    assert_eq!(
        delete_attempts.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "must not attempt DeleteThread after Send admitted the prompt"
    );
    let Reply::Snapshot(snap) = request(&gateway, Command::Snapshot).await else {
        panic!("no snapshot");
    };
    let thread = snap
        .thread(id)
        .expect("completed conversation must be preserved");
    assert_eq!(thread.state, RunState::Complete);
    assert!(
        thread
            .messages
            .iter()
            .any(|m| m.role == Role::User && m.text.contains(&prompt)),
        "user prompt missing: {:?}",
        thread.messages
    );
    assert!(
        thread
            .messages
            .iter()
            .any(|m| m.role == Role::Assistant && m.text.contains(&answer)),
        "assistant response missing: {:?}",
        thread.messages
    );
}

#[tokio::test]
async fn timed_out_create_preserves_completed_conversation_when_send_reply_is_lost() {
    run_timed_out_lost_send_reply_case(false).await;
}

#[tokio::test]
async fn timed_out_create_fails_safe_when_reconciliation_snapshot_fails() {
    run_timed_out_lost_send_reply_case(true).await;
}

async fn run_send_error_after_admission(
    send_error: ErrorReport,
    force_running_snapshot: bool,
) -> (StatusCode, Value, Gateway, Id, String, String, usize, bool) {
    let root = tempfile::tempdir().unwrap();
    let gateway = Gateway::open(root.path()).unwrap();
    let api = ProviderApi::OpenAi;
    let (model, mut requests) = connect(&gateway, api).await;
    let prompt = nonce();
    let answer = nonce();
    let sent_answer = answer.clone();
    let respond_task = tokio::spawn(async move {
        let opened = next_request(&mut requests).await;
        opened.respond(text_response(api, &sent_answer)).await;
    });

    let created_id = std::sync::Arc::new(std::sync::Mutex::new(None));
    let (release_tx, release_rx) = tokio::sync::watch::channel(true);
    let (admitted_tx, _admitted_rx) = tokio::sync::watch::channel(false);
    let (reconcile_tx, mut reconcile_rx) = tokio::sync::watch::channel(false);
    let delete_attempts = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let wrapper = LostSendReply {
        inner: gateway.clone(),
        created_id: created_id.clone(),
        release_send_error: release_rx,
        send_admitted: admitted_tx,
        reconcile_seen: reconcile_tx,
        delete_attempts: delete_attempts.clone(),
        fail_snapshot_after_send: false,
        send_error,
        force_running_snapshot,
    };

    let port = 20_000 + (uuid::Uuid::new_v4().as_u128() % 20_000) as u16;
    let token = nonce();
    let host = format!("127.0.0.1:{port}");
    let router = router(
        GatewayCompatBackend::new(wrapper, root.path().to_path_buf())
            .with_start_grace(Duration::from_secs(5)),
        CompatConfig::loopback(SocketAddr::from(([127, 0, 0, 1], port)), token.clone()).unwrap(),
    )
    .unwrap();

    let req = Request::builder()
        .method(Method::POST)
        .uri(format!("{CONVERSATIONS}/CreateConversation"))
        .header("host", &host)
        .header("content-type", "application/json")
        .header("x-antigravity-csrf-token", &token)
        .body(Body::from(
            json!({
                "title": nonce(),
                "model_alias": model.model,
                "prompt": [{"text": prompt}],
            })
            .to_string()
            .into_bytes(),
        ))
        .unwrap();

    let response = router.oneshot(req).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    respond_task.await.unwrap();
    drop(release_tx);
    let reconciled = *reconcile_rx.borrow_and_update();
    let deletes = delete_attempts.load(std::sync::atomic::Ordering::SeqCst);
    let id = created_id.lock().unwrap().expect("CreateThread committed");
    (
        status, body, gateway, id, prompt, answer, deletes, reconciled,
    )
}

#[tokio::test]
async fn lost_send_reply_without_timeout_preserves_and_returns_completed_conversation() {
    let (status, body, gateway, id, _prompt, answer, deletes, reconciled) =
        run_send_error_after_admission(
            ErrorReport::new(ErrorKind::Unavailable, "simulated lost send reply"),
            false,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], "active", "{body}");
    assert!(reconciled, "rollback reconciliation snapshot must have run");
    assert_eq!(
        deletes, 0,
        "must not attempt DeleteThread after Send admitted the prompt"
    );
    assert_eq!(body["conversation_id"], id.to_string());
    let Reply::Snapshot(snap) = request(&gateway, Command::Snapshot).await else {
        panic!("no snapshot");
    };
    let thread = snap.thread(id).expect("conversation must be preserved");
    assert_eq!(thread.state, RunState::Complete);
    assert!(
        thread
            .messages
            .iter()
            .any(|m| m.role == Role::Assistant && m.text.contains(&answer))
    );
}

#[tokio::test]
async fn storage_error_after_admission_preserves_conversation_and_propagates_error() {
    for force_running_snapshot in [true, false] {
        let report = ErrorReport::new(ErrorKind::Storage, "failed to save run outcome")
            .caused_by(ErrorReport::new(ErrorKind::Storage, "disk full"));
        let (status, body, gateway, id, prompt, _answer, deletes, reconciled) =
            run_send_error_after_admission(report, force_running_snapshot).await;
        assert!(
            reconciled,
            "rollback reconciliation snapshot must have run (force_running={force_running_snapshot})"
        );
        assert_eq!(
            deletes, 0,
            "must not attempt DeleteThread after Send admitted the prompt (force_running={force_running_snapshot})"
        );
        assert_eq!(
            status,
            StatusCode::INTERNAL_SERVER_ERROR,
            "force_running={force_running_snapshot}: {body}"
        );
        assert_eq!(
            body["code"], "internal",
            "force_running={force_running_snapshot}: {body}"
        );
        assert!(
            body["message"]
                .as_str()
                .unwrap_or_default()
                .contains("failed to save run outcome"),
            "force_running={force_running_snapshot}: {body}"
        );
        let detail = &body["details"][0]["debug"];
        assert_eq!(
            detail["kind"], "Storage",
            "force_running={force_running_snapshot}: {body}"
        );
        assert_eq!(
            detail["causes"][0]["kind"], "Storage",
            "force_running={force_running_snapshot}: {body}"
        );
        assert!(
            detail["causes"][0]["message"]
                .as_str()
                .unwrap_or_default()
                .contains("disk full"),
            "force_running={force_running_snapshot}: {body}"
        );
        let Reply::Snapshot(snap) = request(&gateway, Command::Snapshot).await else {
            panic!("no snapshot");
        };
        let thread = snap
            .thread(id)
            .expect("admitted conversation must be preserved");
        assert!(
            thread
                .messages
                .iter()
                .any(|m| m.role == Role::User && m.text.contains(&prompt)),
            "user prompt missing: {:?}",
            thread.messages
        );
    }
}

#[tokio::test]
async fn lost_send_reply_while_running_preserves_conversation_and_propagates_error() {
    let report = ErrorReport::new(ErrorKind::Unavailable, "simulated lost send reply");
    let (status, body, gateway, id, prompt, _answer, deletes, reconciled) =
        run_send_error_after_admission(report, true).await;
    assert!(reconciled, "rollback reconciliation snapshot must have run");
    assert_eq!(
        deletes, 0,
        "must not attempt DeleteThread after Send admitted the prompt"
    );
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["code"], "unavailable", "{body}");
    let Reply::Snapshot(snap) = request(&gateway, Command::Snapshot).await else {
        panic!("no snapshot");
    };
    let thread = snap
        .thread(id)
        .expect("admitted conversation must be preserved");
    assert!(
        thread
            .messages
            .iter()
            .any(|m| m.role == Role::User && m.text.contains(&prompt))
    );
}

#[tokio::test]
async fn gateway_sidecar_journal_records_and_follows_settings_changes() {
    let rig = rig();
    async fn save_settings(rig: &Rig) {
        let Reply::Snapshot(snap) = rig.run(Command::Snapshot).await else {
            panic!("no snapshot");
        };
        assert!(matches!(
            rig.run(Command::SaveSettings(Box::new(snap.settings)))
                .await,
            Reply::Ok
        ));
    }

    save_settings(&rig).await;
    let events = rig
        .ok(
            &format!("{LANGUAGE_SERVER}/GetSidecarEvents"),
            json!({"sidecar_id": "gateway"}),
        )
        .await;
    let listed = events["events"].as_array().unwrap();
    assert!(!listed.is_empty(), "{events}");
    assert!(
        listed.iter().any(|e| e["event_type"] == "settings_changed"),
        "{events}"
    );

    let files = rig
        .ok(
            &format!("{LANGUAGE_SERVER}/ListSidecarLogFiles"),
            json!({"sidecar_id": "gateway"}),
        )
        .await;
    let journal = files["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["name"] == "journal.log")
        .expect("gateway journal.log");
    assert!(journal["size_bytes"].as_u64().unwrap() > 0, "{journal}");

    let response = rig
        .router
        .clone()
        .oneshot(rig.stream_request(json!({"sidecar_id": "gateway", "follow": true})))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body().into_data_stream();
    let mut decoder = EnvelopeDecoder::default();
    let mut lines = Vec::new();
    save_settings(&rig).await;
    while lines.len() < 2 {
        let bytes = tokio::time::timeout(PATIENCE, body.next())
            .await
            .unwrap_or_else(wait("a followed gateway journal line"))
            .expect("the followed stream ended")
            .unwrap();
        for frame in decoder.feed(&bytes).unwrap() {
            assert!(frame.is_data(), "{frame:?}");
            lines.push(frame.decode_json::<Value>().unwrap()["line"].clone());
        }
    }
    assert!(
        lines
            .iter()
            .all(|line| line.as_str().unwrap().contains("settings_changed")),
        "{lines:?}"
    );
}

#[tokio::test]
async fn retained_sidecar_events_survive_more_than_one_batch_of_unrelated_events() {
    let rig = rig();
    let joshua = Id::new_v4();
    rig.save_joshua(joshua, &nonce()).await;
    let sidecar_id = format!("joshua:{joshua}");

    // Emit >512 unrelated thread events so the Joshua event falls outside the
    // newest single `Events` batch (512 entries).
    let Reply::Thread(thread) = rig
        .run(Command::CreateThread {
            title: nonce(),
            mode: Mode::Chat,
        })
        .await
    else {
        panic!("expected thread");
    };
    for _ in 0..560 {
        let reply = rig
            .run(Command::RenameThread {
                id: thread.id,
                title: nonce(),
            })
            .await;
        assert!(matches!(reply, Reply::Ok), "{reply:?}");
    }

    let events = rig
        .ok(
            &format!("{LANGUAGE_SERVER}/GetSidecarEvents"),
            json!({"sidecar_id": sidecar_id}),
        )
        .await;
    let listed = events["events"].as_array().unwrap();
    assert_eq!(listed.len(), 1, "{events}");
    assert_eq!(listed[0]["event_type"], "joshua_changed");

    let files = rig
        .ok(
            &format!("{LANGUAGE_SERVER}/ListSidecarLogFiles"),
            json!({"sidecar_id": sidecar_id}),
        )
        .await;
    let journal = files["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["name"] == "journal.log")
        .expect("journal.log");
    assert!(journal["size_bytes"].as_u64().unwrap() > 0, "{journal}");
    assert!(journal["modified_at_ms"].as_u64().is_some(), "{journal}");

    let response = rig
        .router
        .clone()
        .oneshot(rig.stream_request(json!({"sidecar_id": sidecar_id, "tail_lines": 1})))
        .await
        .unwrap();
    let decoded = frames(response.into_body()).await;
    let data: Vec<_> = decoded.iter().filter(|f| f.is_data()).collect();
    assert_eq!(data.len(), 1, "{decoded:?}");
    let chunk: Value = data[0].decode_json().unwrap();
    assert!(chunk["line"].as_str().unwrap().contains("joshua_changed"));
}

#[tokio::test]
async fn polling_after_joshua_removal_returns_joshua_removed_event() {
    let rig = rig();
    let joshua = Id::new_v4();
    rig.save_joshua(joshua, &nonce()).await;
    let sidecar_id = format!("joshua:{joshua}");

    let initial = rig
        .ok(
            &format!("{LANGUAGE_SERVER}/GetSidecarEvents"),
            json!({"sidecar_id": sidecar_id}),
        )
        .await;
    let cursor = initial["next_cursor"].as_u64().unwrap();

    let deleted = rig.run(Command::DeleteJoshuaInstance { id: joshua }).await;
    assert!(matches!(deleted, Reply::Ok), "{deleted:?}");

    let after = rig
        .ok(
            &format!("{LANGUAGE_SERVER}/GetSidecarEvents"),
            json!({"sidecar_id": sidecar_id, "since_cursor": cursor.to_string()}),
        )
        .await;
    let events = after["events"].as_array().unwrap();
    assert_eq!(events.len(), 1, "{after}");
    assert_eq!(events[0]["event_type"], "joshua_removed");

    // Without a cursor, the removed instance is not found.
    assert_eq!(
        rig.refused(
            &format!("{LANGUAGE_SERVER}/GetSidecarEvents"),
            json!({"sidecar_id": sidecar_id})
        )
        .await,
        "not_found"
    );
    // An unknown Joshua id with a cursor still returns not_found.
    assert_eq!(
        rig.refused(
            &format!("{LANGUAGE_SERVER}/GetSidecarEvents"),
            json!({"sidecar_id": format!("joshua:{}", Id::new_v4()), "since_cursor": "0"})
        )
        .await,
        "not_found"
    );
}

#[tokio::test]
async fn post_admission_provider_failure_preserves_conversation_and_exposes_redacted_error() {
    let rig = rig();
    let (model, mut requests) = connect(&rig.gateway, ProviderApi::OpenAi).await;
    let prompt = nonce();
    let secret = nonce();

    let create_path = format!("{CONVERSATIONS}/CreateConversation");
    let create_req = rig.post(
        &create_path,
        json!({"prompt": [{"text": prompt}], "model_alias": model.model, "title": nonce()}),
    );
    let sent_secret = secret.clone();
    let respond_task = tokio::spawn(async move {
        let opened = next_request(&mut requests).await;
        opened
            .refusal
            .send((
                500,
                None,
                Some(
                    json!({"error": {"message": format!("upstream failed: Bearer {sent_secret}")}}),
                ),
            ))
            .unwrap();
    });
    let (status, created) = create_req.await;
    respond_task.await.unwrap();
    assert_eq!(status, StatusCode::OK, "{created}");
    let id = created["conversation_id"].as_str().unwrap().to_owned();

    // Poll until the run settles (it usually finishes inside start_grace).
    let mut fetched = rig.conversation(&id).await;
    for _ in 0..100 {
        if fetched["run_state"] != "RUN_STATE_RUNNING" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
        fetched = rig.conversation(&id).await;
    }
    assert_eq!(fetched["run_state"], "RUN_STATE_FAILED", "{fetched}");
    let last_error = fetched["last_error"]
        .as_object()
        .expect("last_error present on failed conversation");
    assert!(
        !last_error["code"].as_str().unwrap().is_empty(),
        "{fetched}"
    );
    assert!(
        !last_error["kind"].as_str().unwrap().is_empty(),
        "{fetched}"
    );
    let serialized = fetched.to_string();
    assert!(
        !serialized.contains(&secret),
        "secret leaked in conversation response: {serialized}"
    );
    // The immediate CreateConversation response also carries the failure when
    // it finished inside the start grace window.
    if let Some(created_error) = created.get("last_error") {
        assert!(!created_error.to_string().contains(&secret));
    }
    // ListConversations exposes the same redacted failure.
    let list = rig
        .ok(&format!("{CONVERSATIONS}/ListConversations"), json!({}))
        .await;
    let listed = list["conversations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == id.as_str())
        .expect("failed conversation preserved in list");
    assert_eq!(listed["run_state"], "RUN_STATE_FAILED");
    assert!(listed["last_error"].is_object(), "{listed}");
    assert!(!listed.to_string().contains(&secret));
}
