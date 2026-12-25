//! The accounts agents' git tools use: which key and user name go to which
//! forge or server.
use super::icon;
use crate::forms::{self, Form, Saving};
use crate::pages::Shell;
use crate::ui;
use crate::vault::pick::{self, KeyPick};
use a206_core::ssh_host::SshHost;
use a206_core::{ErrorKind, ErrorReport, ForgeApi, ForgeKind, GitCredential, Settings};
use future_css_gpui::IconName;
use future_css_gpui::components::ButtonVariant;
use gpui_kit::component::input::InputState;
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, ClickEvent, Context, Div, Entity, SharedString, Window, div, px};

/// The login name git servers take.
const SSH_USER: &str = "git";

/// Where a git account is.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Forge {
    Known(&'static Known),
    /// One at an address of its own.
    Other,
    /// Any server, over ssh.
    Ssh,
}

/// A forge everyone knows the address of.
#[derive(Debug, PartialEq)]
struct Known {
    name: &'static str,
    origin: &'static str,
    /// The user name it takes beside any token; empty when that is the
    /// account's own.
    user: &'static str,
}

const KNOWN: [Known; 4] = [
    Known {
        name: "GitHub",
        origin: "https://github.com",
        user: "x-access-token",
    },
    Known {
        name: "GitLab",
        origin: "https://gitlab.com",
        user: "oauth2",
    },
    Known {
        name: "Codeberg",
        origin: "https://codeberg.org",
        user: "",
    },
    Known {
        name: "Gitea",
        origin: "https://gitea.com",
        user: "",
    },
];

impl Forge {
    /// Where `account` is.
    fn of(account: &GitCredential) -> Self {
        let known = KNOWN.iter().find(|known| known.origin == account.origin);
        match known {
            // One with an API of its own shows it.
            Some(known) if account.forge.is_none() => Self::Known(known),
            _ if account.origin.starts_with("ssh://") => Self::Ssh,
            _ => Self::Other,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Known(known) => known.name,
            Self::Other => "Another forge",
            Self::Ssh => "A server, over ssh",
        }
    }

    fn user(self) -> &'static str {
        match self {
            Self::Known(known) => known.user,
            Self::Other => "",
            Self::Ssh => SSH_USER,
        }
    }
}

pub fn card(shell: &Shell, cx: &App) -> Div {
    let gateway = shell.gateway.read(cx);
    let opened = shell.clone();
    let add = ui::button(
        "git",
        "Add an account…",
        ButtonVariant::Secondary,
        gateway.ready(),
        move |_, window, cx| open(&opened, None, window, cx),
    );
    let accounts = &gateway.settings().git_credentials;
    let mut list = div().flex().flex_col();
    if accounts.is_empty() {
        list = list.child(ui::muted(
            "None yet. Agents need one to push, fetch private repositories and work with pull requests.",
            cx,
        ));
    }
    for account in accounts {
        list = list.child(row(shell, account, cx));
    }
    ui::card_with("Git accounts", Some(add), list, cx)
}

/// The API pull requests of `account` go through.
fn api(account: &GitCredential) -> Option<ForgeApi> {
    account
        .forge
        .clone()
        .or_else(|| a206_forge::preset(&account.origin))
}

fn row(shell: &Shell, account: &GitCredential, cx: &App) -> impl IntoElement + use<> {
    let (opened, edited) = (shell.clone(), account.clone());
    let selector = format!("git:{}", account.origin);
    let ssh = account.origin.starts_with("ssh://");
    let pulls = match api(account) {
        _ if ssh => "Push and fetch",
        Some(_) => "Push, fetch and pull requests",
        None => "Push and fetch",
    };
    ui::row(selector.clone(), cx)
        .debug_selector({
            let selector = selector.clone();
            move || selector
        })
        .child(icon(&selector, IconName::GitBranch))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .child(account.origin.clone()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(ui::small(pulls, cx).truncate()),
        )
        .child(
            ui::small(account.credential.clone(), cx)
                .w(px(140.))
                .flex_none()
                .truncate(),
        )
        .child(more(shell, account, cx))
        .on_click(move |_: &ClickEvent, window, cx| open(&opened, Some(&edited), window, cx))
}

fn more(shell: &Shell, account: &GitCredential, cx: &App) -> AnyElement {
    let (shell, account) = (shell.clone(), account.clone());
    let ready = shell.gateway.read(cx).ready();
    let id = format!("git-more-{}", account.origin);
    let name = format!("more:{}", account.origin);
    let menu = ui::more(name, ready, move |menu, _, _| {
        let (editing, edited) = (shell.clone(), account.clone());
        let (gateway, removed) = (shell.gateway.clone(), account.clone());
        menu.item(ui::menu_item("Edit…").on_click(move |_, window, cx| {
            open(&editing, Some(&edited), window, cx);
        }))
        .item(ui::menu_item("Remove…").on_click(move |_, window, cx| {
            let (gateway, origin) = (gateway.clone(), removed.origin.clone());
            ui::confirm(
                format!("Remove {origin}?"),
                "Agents can no longer push there. Its key stays in the vault.",
                "Remove",
                window,
                cx,
                move |_, cx| {
                    let change = |settings: &mut Settings| {
                        settings.git_credentials.retain(|a| a.origin != origin);
                    };
                    gateway.update(cx, |gateway, cx| gateway.save_settings(change, cx));
                },
            );
        }))
    });
    ui::apart(id, menu)
}

fn open(shell: &Shell, edits: Option<&GitCredential>, window: &mut Window, cx: &mut App) {
    let edits = edits.cloned();
    let title = if edits.is_some() {
        "Edit git account"
    } else {
        "Add a git account"
    };
    let form = cx.new(|cx| AccountForm::new(shell, edits, window, cx));
    forms::open(title, 520., form, window, cx);
}

struct AccountForm {
    shell: Shell,
    edits: Option<GitCredential>,
    forge: Forge,
    address: Entity<InputState>,
    user: Entity<InputState>,
    key: KeyPick,
    /// What another forge's pull requests speak; none are offered without.
    kind: Option<ForgeKind>,
    api: Entity<InputState>,
    saving: Saving,
}

impl AccountForm {
    fn new(
        shell: &Shell,
        edits: Option<GitCredential>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let first = Forge::Known(&KNOWN[0]);
        let from = edits.clone().unwrap_or_else(|| GitCredential {
            origin: String::new(),
            username: first.user().to_owned(),
            credential: String::new(),
            forge: None,
        });
        let forge = edits.as_ref().map_or(first, Forge::of);
        let (kind, api) = from.forge.map(|forge| (forge.kind, forge.api)).unzip();
        Self {
            address: forms::line(from.origin, "https://git.example.com", window, cx),
            user: forms::line(from.username, "Your account name there", window, cx),
            key: KeyPick::new(&shell.vault, Some(from.credential), window, cx),
            api: forms::line(
                api.unwrap_or_default(),
                "https://git.example.com/api/v1",
                window,
                cx,
            ),
            shell: shell.clone(),
            edits,
            forge,
            kind,
            saving: Saving::default(),
        }
    }

    fn key(&mut self) -> &mut KeyPick {
        &mut self.key
    }

    fn choose(&mut self, forge: Forge, window: &mut Window, cx: &mut Context<Self>) {
        if forge == self.forge {
            return;
        }
        // A user name the user wrote stays.
        if forms::written(&self.user, cx) == self.forge.user() {
            self.user
                .update(cx, |user, cx| user.set_value(forge.user(), window, cx));
        }
        self.address
            .update(cx, |address, cx| address.set_value("", window, cx));
        self.key.clear(window, cx);
        self.kind = None;
        self.forge = forge;
        cx.notify();
    }

    /// Where the key is sent, as the vault writes it.
    fn origin(&self, cx: &App) -> Option<String> {
        let address = forms::written(&self.address, cx);
        match self.forge {
            Forge::Known(known) => Some(known.origin.to_owned()),
            Forge::Other => pick::origin(&address).filter(|origin| !origin.starts_with("ssh://")),
            Forge::Ssh => {
                let named = match address.split_once("://") {
                    Some(_) => address,
                    None => format!("ssh://{address}"),
                };
                Some(SshHost::parse(&named).ok()?.origin())
            }
        }
    }

    /// The API of another forge, when it has one that can be used.
    fn api(&self, cx: &App) -> Option<ForgeApi> {
        let kind = self.kind.filter(|_| self.forge == Forge::Other)?;
        let api = a206_forge::api_url(&forms::written(&self.api, cx)).ok()?;
        Some(ForgeApi {
            kind,
            api: api.to_string(),
        })
    }

    /// Take `kind`, and write where such a forge has its API unless the user
    /// wrote something else.
    fn speaks(&mut self, kind: Option<ForgeKind>, window: &mut Window, cx: &mut Context<Self>) {
        let written = forms::written(&self.api, cx);
        let usual = |kind: ForgeKind| self.origin(cx).map(|origin| usual_api(kind, &origin));
        let before = self.kind.and_then(usual);
        if written.is_empty() || Some(&written) == before.as_ref() {
            let api = kind.and_then(usual).unwrap_or_default();
            self.api
                .update(cx, |field, cx| field.set_value(api, window, cx));
        }
        self.kind = kind;
        cx.notify();
    }
}

/// Where a forge of `kind` at `origin` has its API, unless it was moved.
fn usual_api(kind: ForgeKind, origin: &str) -> String {
    let path = match kind {
        ForgeKind::GitHub => "api/v3",
        ForgeKind::GitLab => "api/v4",
        ForgeKind::Gitea => "api/v1",
    };
    format!("{origin}/{path}")
}

impl Form for AccountForm {
    fn saving(&mut self) -> &mut Saving {
        &mut self.saving
    }

    fn needs(&self, cx: &App) -> Vec<&'static str> {
        let address = match self.forge {
            Forge::Ssh => "a server",
            Forge::Known(_) | Forge::Other => "an https:// address",
        };
        let spoken = self.forge != Forge::Other || self.kind.is_none();
        forms::lacking([
            (self.origin(cx).is_some(), address),
            (!forms::written(&self.user, cx).is_empty(), "a user name"),
            (self.key.name(cx).is_some(), "a key"),
            (spoken || self.api(cx).is_some(), "an https:// API address"),
        ])
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(origin) = self.origin(cx) else {
            return;
        };
        let account = GitCredential {
            origin,
            username: forms::written(&self.user, cx),
            credential: self.key.name(cx).unwrap_or_default(),
            forge: self.api(cx),
        };
        let (gateway, edits) = (self.shell.gateway.clone(), self.edits.clone());
        let change = |settings: &mut Settings| {
            let accounts = &mut settings.git_credentials;
            let taken = accounts
                .iter()
                .any(|known| known.origin == account.origin && Some(known) != edits.as_ref());
            if taken {
                return Err(ErrorReport::new(
                    ErrorKind::Conflict,
                    format!("there is an account for {} already", account.origin),
                ));
            }
            forms::put(accounts, edits.as_ref(), account)
        };
        let doing = "Saving the git account";
        forms::save_settings(self, &gateway, doing, change, window, cx, |_, _, _| {});
    }
}

impl Render for AccountForm {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        let forges: Vec<(Forge, SharedString)> = KNOWN
            .iter()
            .map(Forge::Known)
            .chain([Forge::Other, Forge::Ssh])
            .map(|forge| (forge, forge.label().into()))
            .collect();
        let forge = ui::choice("Where", &self.forge, forges, {
            let this = this.clone();
            move |forge, window, cx| {
                this.update(cx, |form, cx| form.choose(forge, window, cx))
                    .ok();
            }
        });
        let origin = self.origin(cx);
        let api = match self.forge {
            Forge::Known(known) => a206_forge::preset(known.origin),
            Forge::Other => self.api(cx),
            Forge::Ssh => None,
        };
        let also = api
            .and_then(|api| pick::origin(&api.api))
            .filter(|api| Some(api) != origin.as_ref())
            .map(|origin| pick::Also {
                origin,
                what: "pull requests",
            });
        let label = match self.forge {
            Forge::Known(known) => known.name.to_owned(),
            Forge::Other | Forge::Ssh => forms::written(&self.address, cx)
                .rsplit('/')
                .next()
                .unwrap_or_default()
                .to_owned(),
        };
        let key = pick::For {
            origin,
            also,
            label: &label,
            optional: false,
        };
        let user_hint = match self.forge {
            Forge::Known(known) if !known.user.is_empty() => {
                "What this forge takes beside a token. Leave it as it is."
            }
            Forge::Known(_) | Forge::Other => "Your account name there.",
            Forge::Ssh => "Used when a repository’s address names none.",
        };
        let verb = if self.edits.is_some() { "Save" } else { "Add" };
        let mut fields =
            forms::fields().child(forms::field("Where", None, div().flex().child(forge), cx));
        fields = match self.forge {
            Forge::Known(_) => fields,
            Forge::Other => fields.child(forms::line_field("Address", None, &self.address, cx)),
            Forge::Ssh => fields.child(forms::line_field(
                "Server",
                Some("Such as git.example.com, or ssh://git.example.com:2222."),
                &self.address,
                cx,
            )),
        };
        fields = fields
            .child(self.key.field(Self::key, &key, cx))
            .child(forms::line_field(
                "User name",
                Some(user_hint),
                &self.user,
                cx,
            ));
        if self.forge == Forge::Other {
            let kinds = [ForgeKind::GitHub, ForgeKind::GitLab, ForgeKind::Gitea]
                .map(|kind| (Some(kind), SharedString::from(kind.label())));
            let kinds = [(None, "None".into())].into_iter().chain(kinds).collect();
            let kind = ui::choice(
                "Pull requests",
                &self.kind,
                kinds,
                move |kind, window, cx| {
                    this.update(cx, |form, cx| form.speaks(kind, window, cx))
                        .ok();
                },
            );
            let hint = "Which forge its API speaks like, so agents can read, open and merge pull requests.";
            fields = fields.child(forms::field(
                "Pull requests",
                Some(hint),
                div().flex().child(kind),
                cx,
            ));
            if self.kind.is_some() {
                fields = fields.child(forms::line_field("API address", None, &self.api, cx));
            }
        }
        fields.child(forms::footer(self, verb, cx))
    }
}
