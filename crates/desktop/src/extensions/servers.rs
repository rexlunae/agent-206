//! MCP servers: which are set up, how each stands, and which of its tools
//! agents may call.
use super::named;
use crate::pages::Shell;
use crate::ui::{self, Colors, Pressable as _};
use a206_core::{Command, McpServerConfig, McpServerStatus, Snapshot};
use future_css_gpui::IconName;
use future_css_gpui::components::EmptyState;
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, ClickEvent, Div, Window, div, px};

mod details;
mod form;

/// Open the form for a server that is not set up yet.
pub fn add(shell: &Shell, window: &mut Window, cx: &mut App) {
    form::open(shell, None, window, cx);
}

/// How the server `name` stands: disconnected until the gateway says so.
fn status(snapshot: &Snapshot, name: &str) -> McpServerStatus {
    let mut servers = snapshot.mcp_servers.iter();
    servers
        .find(|server| server.name == name)
        .cloned()
        .unwrap_or_default()
}

/// Change the setup of the server `name`.
fn change(shell: &Shell, name: &str, cx: &mut App, change: impl FnOnce(&mut McpServerConfig)) {
    shell.gateway.update(cx, |gateway, cx| {
        gateway.save_settings(
            |settings| {
                let mut servers = settings.mcp_servers.iter_mut();
                if let Some(server) = servers.find(|server| server.name == name) {
                    change(server);
                }
            },
            cx,
        );
    });
}

/// Connect the server `name`, or disconnect it when it is up.
fn connect(name: &str, up: bool) -> Command {
    let name = name.to_owned();
    if up {
        Command::DisconnectMcpServer { name }
    } else {
        Command::ConnectMcpServer { name }
    }
}

/// Ask before the server `name` is removed; `removed` runs once it is.
fn ask_to_remove(
    shell: &Shell,
    name: &str,
    window: &mut Window,
    cx: &mut App,
    removed: impl Fn(&mut Window, &mut App) + 'static,
) {
    let (shell, name) = (shell.clone(), name.to_owned());
    ui::confirm(
        format!("Remove “{name}”?"),
        "Its setup and what you allowed its tools are forgotten.",
        "Remove",
        window,
        cx,
        move |window, cx| {
            shell.gateway.update(cx, |gateway, cx| {
                gateway.save_settings(
                    |settings| settings.mcp_servers.retain(|server| server.name != name),
                    cx,
                );
            });
            removed(window, cx);
        },
    );
}

fn more(shell: &Shell, server: &McpServerConfig, up: bool, ready: bool) -> AnyElement {
    let (shell, server) = (shell.clone(), server.clone());
    let name = server.name.clone();
    let menu = ui::more(format!("more:{name}"), ready, move |menu, _, _| {
        let label = if up { "Disconnect" } else { "Connect" };
        let (connecting, editing, removing) = (shell.clone(), shell.clone(), shell.clone());
        let (command, edited) = (connect(&server.name, up), server.clone());
        let name = server.name.clone();
        menu.when(server.enabled, |menu| {
            menu.item(ui::menu_item(label).on_click(move |_, _, cx| {
                connecting.send("Connecting the server", command.clone(), cx);
            }))
        })
        .item(ui::menu_item("Edit…").on_click(move |_, window, cx| {
            form::open(&editing, Some(&edited), window, cx);
        }))
        .item(ui::menu_item("Remove…").on_click(move |_, window, cx| {
            ask_to_remove(&removing, &name, window, cx, |_, _| {});
        }))
    });
    ui::apart(format!("server-more-{name}"), menu)
}

fn row(shell: &Shell, snapshot: &Snapshot, server: &McpServerConfig, cx: &App) -> AnyElement {
    let c = Colors::of(cx);
    let ready = shell.gateway.read(cx).ready();
    let status = status(snapshot, &server.name);
    let name = server.name.clone();
    let named_as = format!("server:{name}");
    let tools = match status.tools.len() {
        0 => String::new(),
        tools => ui::count(tools, "tool", "tools"),
    };
    let toggle = {
        let (shell, name) = (shell.clone(), name.clone());
        ui::switch(
            format!("Enable {name}"),
            server.enabled,
            ready,
            move |on, _, cx| change(&shell, &name, cx, |server| server.enabled = *on),
        )
    };
    let opened = shell.clone();
    ui::row(format!("server-{name}"), cx)
        .debug_selector(move || named_as)
        .pressable(cx)
        .gap_3()
        .child(named(
            &name,
            IconName::Terminal,
            server.enabled,
            name.clone(),
            cx,
        ))
        .child(
            ui::clipped(server.place().to_owned())
                .text_color(c.muted)
                .font_family(ui::mono(cx))
                .text_xs(),
        )
        .child(ui::small(tools, cx).flex_none())
        .child(ui::status_pill(status.state.label(), status.state.tone(), cx).flex_none())
        .child(ui::apart(format!("server-on-{name}"), toggle))
        .child(more(shell, server, status.state.is_up(), ready))
        .on_click(move |_: &ClickEvent, window, cx| {
            details::open(&opened, name.clone(), window, cx);
        })
        .into_any_element()
}

pub fn list(shell: &Shell, cx: &App) -> Div {
    let snapshot = shell.gateway.read(cx).snapshot.clone();
    let servers = &snapshot.settings.mcp_servers;
    if servers.is_empty() {
        return div().child(
            EmptyState::new("servers-empty", "No MCP servers")
                .icon(IconName::Terminal)
                .description(
                    "A server adds its own tools: a program on the gateway’s computer, or one reached over HTTP.",
                ),
        );
    }
    let rows: Vec<AnyElement> = servers
        .iter()
        .map(|server| row(shell, &snapshot, server, cx))
        .collect();
    let rows = div().flex().flex_col().children(rows);
    div()
        .w_full()
        .min_w(px(0.))
        .child(ui::card("MCP servers", rows, cx))
}
