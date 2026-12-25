//! The workspace: the rail on the left, the list beside Chat and Settings,
//! and the page that is open.
use crate::chat::ChatArea;
use crate::gateway::{Gateway, Link};
use crate::pages::{Pages, Shell};
use crate::places::{Place, RAIL, Section};
use crate::settings::SettingsArea;
use crate::theme;
use crate::ui::{Colors, Pressable as _, Shades as _, Tone};
use crate::vault::{Vault, pair};
use future_css_gpui::IconName;
use future_css_gpui::components::{Icon, IconSize};
use gpui_kit::component::{TitleBar, WindowExt};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, ClickEvent, Context, Entity, Image, ImageFormat, MouseButton, SharedString,
    Window, WindowAppearance, div, img, px,
};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

/// How often the window is drawn again for the ages it shows.
const AGE_REFRESH: Duration = Duration::from_secs(30);

/// The Agent 206 brand mark, decoded once for the title bar.
fn app_icon() -> Arc<Image> {
    static ICON: OnceLock<Arc<Image>> = OnceLock::new();
    ICON.get_or_init(|| {
        Arc::new(Image::from_bytes(
            ImageFormat::Png,
            include_bytes!("../../ui/assets/agent206.png").to_vec(),
        ))
    })
    .clone()
}

/// The open window.
pub struct Workspace {
    pub gateway: Entity<Gateway>,
    vault: Entity<Vault>,
    /// The gateway process the user was asked to let use the vault, or that
    /// could use it already.
    asked_for: Option<u32>,
    pub place: Place,
    /// Whether the left navigation sidebar is expanded (true) or collapsed to an icon rail.
    sidebar_open: bool,
    chat: Entity<ChatArea>,
    settings: Entity<SettingsArea>,
    pages: Entity<Pages>,
    themed: Option<(theme::Saved, WindowAppearance)>,
}

impl Workspace {
    pub fn new(gateway: Entity<Gateway>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let vault = cx.new(|cx| Vault::new(gateway.clone(), cx));
        let shell = Shell {
            gateway: gateway.clone(),
            vault: vault.clone(),
            workspace: cx.entity().downgrade(),
        };
        let chat = cx.new(|cx| ChatArea::new(shell.clone(), window, cx));
        let settings = cx.new(|cx| SettingsArea::new(shell.clone(), cx));
        let pages = cx.new(|cx| Pages::new(shell, cx));
        // How long ago things happened goes stale by itself.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(AGE_REFRESH).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        })
        .detach();
        cx.observe_in(&gateway, window, |this, _, window, cx| {
            this.follow_theme(window, cx);
            this.follow_vault(window, cx);
            cx.notify();
        })
        .detach();
        cx.observe_in(&vault, window, |this, _, window, cx| {
            this.follow_vault(window, cx)
        })
        .detach();
        cx.observe_window_appearance(window, |this, window, cx| {
            this.follow_theme(window, cx);
        })
        .detach();
        // The user may come back from adding a key in a terminal.
        cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.vault.update(cx, Vault::read_credentials);
            }
        })
        .detach();
        let mut workspace = Self {
            gateway,
            vault,
            asked_for: None,
            place: Place::Home,
            sidebar_open: true,
            chat,
            settings,
            pages,
            themed: None,
        };
        workspace.follow_theme(window, cx);
        window.set_window_title(&workspace.window_title(cx));
        workspace
    }

    /// Apply the gateway's saved theme when it or the system appearance
    /// changed: on the first snapshot, after a save, or when an agent
    /// changed it.
    fn follow_theme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let gateway = self.gateway.read(cx);
        let loaded = gateway.loaded;
        if !loaded && self.themed.is_some() {
            return;
        }
        let saved = theme::Saved::of(gateway.settings());
        let appearance = window.appearance();
        let chosen = theme::from_settings(gateway.settings(), appearance);
        let key = (saved, appearance);
        if self.themed.as_ref() == Some(&key) {
            return;
        }
        theme::apply(chosen, Some(window), cx);
        self.themed = loaded.then_some(key);
        cx.notify();
    }

    /// A gateway that starts again cannot use the vault until it is paired:
    /// ask for that once. When it loses the vault later, the user locked it.
    fn follow_vault(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let gateway = self.gateway.read(cx);
        let running = pair::running(gateway);
        if let Some(info) = running.filter(|info| info.vault_paired == Some(true)) {
            self.asked_for = Some(info.pid);
            return;
        }
        let need = pair::need(gateway, self.vault.read(cx).status.as_ref());
        let Some((pid, need)) = need.filter(|(pid, _)| self.asked_for != Some(*pid)) else {
            return;
        };
        // Not over something the user is doing.
        if window.has_active_dialog(cx) {
            return;
        }
        self.asked_for = Some(pid);
        let vault = self.vault.clone();
        window.defer(cx, move |window, cx| pair::ask(&vault, &need, window, cx));
    }

    /// Open `place`.
    pub fn open(&mut self, place: Place, window: &mut Window, cx: &mut Context<Self>) {
        self.place = place;
        match place {
            Place::Chat(id) => self.chat.update(cx, |chat, cx| chat.open(id, window, cx)),
            Place::Settings(section) => {
                self.settings
                    .update(cx, |settings, cx| settings.open(section, cx));
            }
            place => self
                .pages
                .update(cx, |pages, cx| pages.open(place, window, cx)),
        }
        window.set_window_title(&self.window_title(cx));
        cx.notify();
    }

    /// The current page's title for the title bar and OS window title.
    fn page_title(&self, cx: &App) -> String {
        match self.place {
            Place::Settings(section) => format!("Settings — {}", section.label()),
            Place::Chat(id) => {
                let open = id.or_else(|| self.chat.read(cx).open_id());
                open.and_then(|id| self.gateway.read(cx).snapshot.thread(id))
                    .map(|thread| thread.title.trim())
                    .filter(|title| !title.is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| "Chat".to_owned())
            }
            place => place.label().to_owned(),
        }
    }

    fn window_title(&self, cx: &App) -> String {
        format!("Agent 206 — {}", self.page_title(cx))
    }

    fn title_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let c = Colors::of(cx);
        let toggle_label = if self.sidebar_open {
            "Collapse sidebar"
        } else {
            "Expand sidebar"
        };
        let subtitle = self.page_title(cx);
        TitleBar::new()
            .bg(c.chrome)
            .border_color(c.border_subtle)
            .text_color(c.chrome_text)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .min_w_0()
                    .child(
                        div()
                            .id("toggle-sidebar")
                            .debug_selector(|| "Toggle sidebar".to_owned())
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(24.))
                            .rounded_md()
                            .pressable(cx)
                            .text_color(c.chrome_text)
                            .hover(|el| el.bg(c.chrome_hover))
                            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                                window.prevent_default();
                                cx.stop_propagation();
                            })
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.sidebar_open = !this.sidebar_open;
                                cx.notify();
                            }))
                            .child(
                                Icon::new("toggle-sidebar-icon", IconName::Sidebar)
                                    .size(IconSize::Sm)
                                    .label(crate::ui::name(toggle_label)),
                            ),
                    )
                    .child(
                        img(app_icon())
                            .id("app-icon")
                            .size(px(18.))
                            .rounded(px(4.))
                            .flex_none(),
                    )
                    .child(
                        div()
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .text_sm()
                            .flex_none()
                            .child("Agent 206"),
                    )
                    .child(div().text_sm().text_color(c.chrome_muted).child("—"))
                    .child(
                        div()
                            .text_sm()
                            .text_color(c.chrome_muted)
                            .truncate()
                            .child(subtitle),
                    ),
            )
    }

    /// Show the agent `id` on the Agents page.
    pub fn show_agent(&mut self, id: String, cx: &mut Context<Self>) {
        self.pages.update(cx, |pages, cx| pages.show_agent(id, cx));
    }

    fn rail(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let c = Colors::of(cx);
        let narrow = !self.sidebar_open;
        let shown = self.place;
        let mut rail = div()
            .id("rail")
            .debug_selector(|| "sidebar".to_owned())
            .flex()
            .flex_col()
            .flex_none()
            .h_full()
            .w(if narrow { px(56.) } else { px(212.) })
            .bg(c.chrome)
            .text_color(c.chrome_text)
            .border_r_1()
            .border_color(c.border_subtle)
            .py_2()
            .overflow_y_scroll();
        for group in RAIL.iter() {
            if let Some(heading) = group.heading {
                rail = rail.child(if narrow {
                    div()
                        .mx_3()
                        .my_2()
                        .h(px(1.))
                        .bg(c.border_subtle)
                        .into_any_element()
                } else {
                    div()
                        .px_4()
                        .pt_3()
                        .pb_1()
                        .text_xs()
                        .text_color(c.chrome_muted)
                        .child(heading.to_uppercase())
                        .into_any_element()
                });
            }
            for place in group.places {
                rail = rail.child(self.rail_entry(*place, shown, narrow, cx));
            }
        }
        rail.child(div().flex_1())
            .child(self.rail_entry(Place::Settings(Section::General), shown, narrow, cx))
            .child(self.gateway_badge(narrow, cx))
    }

    fn rail_entry(
        &self,
        place: Place,
        shown: Place,
        narrow: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let c = Colors::of(cx);
        let current = place.is_current(shown);
        let badge = self.rail_badge(place, cx);
        let (badge_fill, badge_text) = if place == Place::Running {
            (c.info, c.on_info)
        } else {
            (c.warning, c.on_warning)
        };
        div()
            .id(SharedString::from(format!("nav-{}", place.label())))
            .flex()
            .items_center()
            .gap_3()
            .mx_2()
            .px(px(10.))
            .h(px(32.))
            .rounded_md()
            .pressable(cx)
            .text_sm()
            .relative()
            .when(current, |row| {
                // Some designs paint the selection like the rail; the bar
                // marks it in all of them.
                row.bg(c.nav_selected)
                    .text_color(c.nav_selected_text)
                    .child(
                        div()
                            .absolute()
                            .left(px(0.))
                            .top(px(7.))
                            .bottom(px(7.))
                            .w(px(3.))
                            .rounded_full()
                            .bg(c.nav_selected_text),
                    )
            })
            .when(!current, |row| {
                row.text_color(c.chrome_text)
                    .hover(|row| row.bg(c.chrome_hover))
            })
            .child(
                Icon::new(
                    SharedString::from(format!("nav-icon-{}", place.label())),
                    place.icon(),
                )
                .size(IconSize::Sm)
                .label(crate::ui::name(place.label())),
            )
            .when(!narrow, |row| {
                row.child(div().flex_1().child(place.label()))
            })
            .when_some(badge, |row, badge| {
                if narrow {
                    row.child(
                        div()
                            .absolute()
                            .top(px(4.))
                            .right(px(4.))
                            .size(px(8.))
                            .rounded_full()
                            .bg(badge_fill),
                    )
                } else {
                    row.child(
                        div()
                            .px_1p5()
                            .rounded_full()
                            .bg(badge_fill)
                            .text_color(badge_text)
                            .text_xs()
                            .child(badge.to_string()),
                    )
                }
            })
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                let target = match place {
                    Place::Chat(_) => Place::Chat(this.chat.read(cx).open_id()),
                    other => other,
                };
                this.open(target, window, cx);
            }))
            .into_any_element()
    }

    /// How many things on the page wait for the user, for the rail.
    fn rail_badge(&self, place: Place, cx: &App) -> Option<usize> {
        let snapshot = &self.gateway.read(cx).snapshot;
        let n = match place {
            Place::Inbox => crate::pages::inbox::waiting_count(snapshot),
            Place::Running => snapshot
                .threads
                .iter()
                .filter(|t| t.state.is_active())
                .count(),
            _ => 0,
        };
        (n > 0).then_some(n)
    }

    fn gateway_badge(&self, narrow: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let c = Colors::of(cx);
        let gateway = self.gateway.read(cx);
        let tone = link_tone(&gateway.link);
        let label = gateway.link.label();
        div()
            .id("gateway-status")
            .mx_2()
            .mt_1()
            .px_2()
            .h(px(32.))
            .flex()
            .items_center()
            .gap_2()
            .rounded_md()
            .pressable(cx)
            .bg(tone.subtle(&c))
            .text_color(tone.text(&c))
            .text_xs()
            .child(
                div()
                    .flex_none()
                    .size(px(9.))
                    .ml(px(3.))
                    .rounded_full()
                    .bg(tone.fill(&c)),
            )
            .when(!narrow, |row| {
                row.child(
                    div()
                        .flex_1()
                        .truncate()
                        .child(format!("Gateway {}", label.to_lowercase())),
                )
            })
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                this.open(Place::Settings(Section::Gateway), window, cx);
            }))
    }

    fn banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let c = Colors::of(cx);
        let gateway = self.gateway.read(cx);
        let failure = gateway.failure.clone()?;
        let text = format!("{} failed: {:#}", failure.doing, failure.report);
        let copy_text = text.clone();
        Some(
            div()
                .flex()
                .items_center()
                .gap_3()
                .px_4()
                .py_2()
                .bg(c.danger_subtle)
                .text_color(c.danger_text)
                .text_sm()
                .border_b_1()
                .border_color(c.border_subtle)
                .child(
                    Icon::new("failure-icon", IconName::Error)
                        .size(IconSize::Sm)
                        .color(c.danger_text)
                        .decorative(),
                )
                .child(
                    div().flex_1().min_w_0().child(
                        gpui_kit::component::text::TextView::markdown(
                            "failure-banner-text",
                            crate::ui::escape_markdown(&text),
                        )
                        .selectable(true)
                        .text_color(c.danger_text),
                    ),
                )
                .child(crate::ui::button(
                    "copy-failure",
                    "Copy",
                    future_css_gpui::components::ButtonVariant::Ghost,
                    true,
                    move |_, _, cx| {
                        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(
                            copy_text.clone(),
                        ));
                    },
                ))
                .child(
                    future_css_gpui::components::Button::new("dismiss-failure", "Dismiss")
                        .variant(future_css_gpui::components::ButtonVariant::Ghost)
                        .size(future_css_gpui::components::ButtonSize::Sm)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.gateway.update(cx, |gateway, cx| {
                                gateway.failure = None;
                                cx.notify();
                            });
                        })),
                )
                .into_any_element(),
        )
    }
}

/// The tone of the gateway's status: green when connected, and so on.
pub fn link_tone(link: &Link) -> Tone {
    match link {
        Link::Connected => Tone::Success,
        Link::Connecting => Tone::Info,
        Link::Stopped | Link::NotSetUp(_) => Tone::Warning,
        Link::Offline(_) => Tone::Danger,
    }
}

impl Render for Workspace {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = Colors::of(cx);
        let content: AnyElement = match self.place {
            Place::Chat(_) => self.chat.clone().into_any_element(),
            Place::Settings(_) => self.settings.clone().into_any_element(),
            _ => self.pages.clone().into_any_element(),
        };
        div()
            .id("workspace")
            .size_full()
            .flex()
            .flex_col()
            .bg(c.canvas)
            .text_color(c.text)
            .font_family(gpui_kit::component::Theme::global(cx).font_family.clone())
            .child(self.title_bar(cx))
            .child(
                div().flex().flex_1().min_h_0().child(self.rail(cx)).child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .children(self.banner(cx))
                        .child(div().flex_1().min_h_0().child(content)),
                ),
            )
    }
}
