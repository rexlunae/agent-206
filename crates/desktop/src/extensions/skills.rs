//! Skills: instructions in the gateway's profile and in projects, which
//! agents get once the user approved them as they are.
use super::{audit, named};
use crate::gateway::{self, Fresh, Line};
use crate::pages::Shell;
use crate::ui::{self, Colors, Pressable as _};
use a206_core::extension::words::skill_state;
use a206_core::words::bytes;
use a206_core::{Command, ErrorReport, Id, Reply, SkillReviewFile, SkillSummary, SkillText};
use future_css_gpui::IconName;
use future_css_gpui::components::{ButtonVariant, EmptyState, Icon, IconSize};
use gpui_kit::component::WindowExt;
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, ClickEvent, Context, Div, SharedString, Window, div, px};
use std::collections::BTreeSet;

/// The folder a skill is in: a project's, or the profile's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Folder(Option<Id>);

impl Folder {
    fn list(self) -> Command {
        match self.0 {
            Some(project) => Command::ProjectSkills { project },
            None => Command::Skills,
        }
    }

    fn read(self, name: String) -> Command {
        match self.0 {
            Some(project) => Command::ReadProjectSkill { project, name },
            None => Command::ReadSkill { name },
        }
    }

    /// Approve the text that has `digest`, or turn the skill off without one.
    fn set(self, name: String, digest: Option<String>) -> Command {
        let enabled = digest.is_some();
        match self.0 {
            Some(project) => Command::SetProjectSkillEnabled {
                project,
                name,
                enabled,
                digest,
            },
            None => Command::SetSkillEnabled {
                name,
                enabled,
                digest,
            },
        }
    }
}

/// What each folder holds, or why it was not read: one that cannot be read
/// hides none of the others.
type Folders = Vec<(Folder, Result<Vec<SkillSummary>, ErrorReport>)>;

pub struct Skills {
    shell: Shell,
    folders: Fresh<Folders>,
}

async fn read_all(line: Line, projects: Vec<Id>) -> Result<Folders, ErrorReport> {
    let mut found = Vec::new();
    for folder in [None].into_iter().chain(projects.into_iter().map(Some)) {
        let folder = Folder(folder);
        let skills = line.ask(folder.list()).await.and_then(|reply| match reply {
            Reply::Skills(skills) => Ok(skills),
            _ => Err(gateway::unexpected("the skills")),
        });
        found.push((folder, skills));
    }
    Ok(found)
}

impl Skills {
    pub fn new(shell: Shell, cx: &mut Context<Self>) -> Self {
        cx.observe(&shell.gateway, |_, _, cx| cx.notify()).detach();
        Self {
            shell,
            folders: Fresh::default(),
        }
    }

    pub fn reread(&mut self, cx: &mut Context<Self>) {
        self.folders.again();
        cx.notify();
    }

    fn row(&self, folder: Folder, skill: &SkillSummary, cx: &mut Context<Self>) -> AnyElement {
        let (tone, state) = skill_state(skill);
        let key = match folder.0 {
            Some(project) => format!("skill-{project}-{}", skill.name),
            None => format!("skill-{}", skill.name),
        };
        let name = match &skill.emoji {
            Some(emoji) => format!("{emoji} {}", skill.name),
            None => skill.name.clone(),
        };
        let (named_as, skill) = (format!("skill:{}", skill.name), skill.clone());
        let missing = (!skill.unmet.is_empty()).then(|| ui::small("Not usable here", cx));
        let page = cx.entity().downgrade();
        let shell = self.shell.clone();
        ui::row(key.clone(), cx)
            .debug_selector(move || named_as)
            .pressable(cx)
            .gap_3()
            .child(named(&key, IconName::File, skill.enabled, name, cx))
            .child(
                ui::clipped(skill.description.clone().unwrap_or_default())
                    .text_color(Colors::of(cx).muted),
            )
            .children(missing.map(Div::flex_none))
            .child(ui::chip(state, tone, cx))
            .on_click(move |_: &ClickEvent, window, cx| {
                let page = page.clone();
                review(&shell, folder, skill.clone(), window, cx, move |cx| {
                    page.update(cx, Self::reread).ok();
                });
            })
            .into_any_element()
    }
}

impl Render for Skills {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let gateway = self.shell.gateway.clone();
        let snapshot = gateway.read(cx).snapshot.clone();
        let projects = snapshot.projects.iter().map(|project| project.id);
        let projects = projects.collect();
        gateway::keep_fresh_by(
            self,
            &gateway,
            |this| &mut this.folders,
            |_, line| read_all(line, projects),
            cx,
        );
        let mut body = div().flex().flex_col().gap_4();
        let Some(folders) = self.folders.value.clone() else {
            return match &self.folders.failure {
                Some(report) => ui::problem("The skills were not read", report, cx),
                None => ui::muted("Reading…", cx),
            };
        };
        let none = folders
            .iter()
            .all(|(_, skills)| matches!(skills, Ok(skills) if skills.is_empty()));
        if none {
            return body.child(
                EmptyState::new("skills-empty", "No skills")
                    .icon(IconName::File)
                    .description(
                        "Put a folder with a SKILL.md into skills/ of the gateway’s profile, or into .agent206/skills/ of a project.",
                    ),
            );
        }
        for (folder, skills) in &folders {
            let title = match folder.0 {
                None => "For every agent".to_owned(),
                Some(id) => {
                    let mut projects = snapshot.projects.iter();
                    let project = projects.find(|project| project.id == id);
                    let Some(project) = project else {
                        continue;
                    };
                    format!("In {}", project.name)
                }
            };
            let content = match skills {
                Ok(skills) if skills.is_empty() => continue,
                Ok(skills) => {
                    let rows: Vec<AnyElement> = skills
                        .iter()
                        .map(|skill| self.row(*folder, skill, cx))
                        .collect();
                    div().flex().flex_col().children(rows)
                }
                Err(report) => ui::problem("They were not read", report, cx),
            };
            body = body.child(ui::card(title, content, cx));
        }
        body
    }
}

/// Open the skill's exact text, to approve it or turn it off. `settled` runs
/// once either was done.
fn review(
    shell: &Shell,
    folder: Folder,
    skill: SkillSummary,
    window: &mut Window,
    cx: &mut App,
    settled: impl Fn(&mut App) + 'static,
) {
    let title = SharedString::from(skill.name.clone());
    let shell = shell.clone();
    let view = cx.new(|cx| {
        cx.observe(&shell.gateway, |_, _, cx| cx.notify()).detach();
        let mut review = Review {
            shell,
            folder,
            skill,
            text: None,
            opened: BTreeSet::new(),
            busy: false,
            failure: None,
            settled: Box::new(settled),
        };
        review.read(cx);
        review
    });
    ui::show(move |_| title.clone(), 860., view, window, cx);
}

struct Review {
    shell: Shell,
    folder: Folder,
    skill: SkillSummary,
    /// The text shown. It is not read again by itself: what the user
    /// approves is what they were shown.
    text: Option<SkillText>,
    /// The other files whose text is shown.
    opened: BTreeSet<String>,
    busy: bool,
    failure: Option<(&'static str, ErrorReport)>,
    settled: Box<dyn Fn(&mut App)>,
}

impl Review {
    fn read(&mut self, cx: &mut Context<Self>) {
        // One that cannot be read says why already.
        if self.skill.failure.is_some() || std::mem::replace(&mut self.busy, true) {
            return;
        }
        self.failure = None;
        let gateway = self.shell.gateway.clone();
        let command = self.folder.read(self.skill.name.clone());
        gateway::read(&gateway, command, cx, |this, result, _| {
            this.busy = false;
            match result {
                Ok(Reply::Skill(text)) => this.text = Some(text),
                Ok(_) => {
                    let report = gateway::unexpected("the skill");
                    this.failure = Some(("It was not read", report));
                }
                Err(report) => this.failure = Some(("It was not read", report)),
            }
        });
        cx.notify();
    }

    fn set(&mut self, digest: Option<String>, window: &Window, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.busy, true) {
            return;
        }
        self.failure = None;
        let gateway = self.shell.gateway.clone();
        let failed = if digest.is_some() {
            "It was not approved"
        } else {
            "It was not turned off"
        };
        let command = self.folder.set(self.skill.name.clone(), digest);
        gateway::change(
            &gateway,
            "Changing the skill",
            command,
            window,
            cx,
            move |this: &mut Self, result, window, cx| {
                this.busy = false;
                match result {
                    Ok(_) => {
                        window.close_dialog(cx);
                        (this.settled)(cx);
                    }
                    Err(report) => this.failure = Some((failed, report)),
                }
            },
        );
        cx.notify();
    }

    fn file(&self, file: &SkillReviewFile, cx: &mut Context<Self>) -> Div {
        let path = file.path.clone();
        let open = self.opened.contains(&path);
        let label = format!("file:{path}");
        let row = ui::row(format!("skill-file-{path}"), cx)
            .debug_selector(move || label)
            .child(
                Icon::new(
                    SharedString::from(format!("skill-file-icon-{path}")),
                    if open {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronEnd
                    },
                )
                .size(IconSize::Sm)
                .decorative(),
            )
            .child(ui::clipped(path.clone()).font_family(ui::mono(cx)))
            .child(ui::small(bytes(file.bytes), cx));
        match &file.text {
            Some(text) => {
                let row =
                    row.pressable(cx)
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            if !this.opened.remove(&path) {
                                this.opened.insert(path.clone());
                            }
                            cx.notify();
                        }));
                let text = open.then(|| ui::code(text.clone(), cx));
                div().flex().flex_col().child(row).children(text)
            }
            None => div().child(row.child(ui::small(
                "Not text: look at it yourself before you approve",
                cx,
            ))),
        }
    }

    fn footer(&self, cx: &mut Context<Self>) -> Div {
        let ready = !self.busy && self.shell.gateway.read(cx).ready();
        let digest = self.text.as_ref().map(|text| text.digest.clone());
        // On, and the text shown is the one that was approved.
        let approved = self.skill.enabled && digest == self.skill.digest;
        let mut row = div().flex().justify_end().gap_2();
        if self.failure.is_some() && self.skill.failure.is_none() {
            row = row.child(ui::button(
                "skill",
                "Read it again",
                ButtonVariant::Ghost,
                ready,
                cx.listener(|this, _, _, cx| this.read(cx)),
            ));
        }
        if self.skill.enabled || self.skill.changed {
            row = row.child(ui::button(
                "skill",
                "Turn off",
                ButtonVariant::Secondary,
                ready,
                cx.listener(|this, _, window, cx| this.set(None, window, cx)),
            ));
        }
        if let Some(digest) = digest.filter(|_| !approved) {
            row = row.child(ui::button(
                "skill",
                "Approve and enable",
                ButtonVariant::Primary,
                ready,
                cx.listener(move |this, _, window, cx| {
                    this.set(Some(digest.clone()), window, cx);
                }),
            ));
        }
        row
    }
}

impl Render for Review {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (tone, state) = skill_state(&self.skill);
        let mut body = div().flex().flex_col().gap_4().child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(ui::status_pill(state, tone, cx))
                .children(
                    self.skill
                        .description
                        .clone()
                        .map(|description| div().text_sm().child(description)),
                ),
        );
        if !self.skill.unmet.is_empty() {
            let unmet = self.skill.unmet.iter();
            let unmet = unmet.map(|unmet| div().text_sm().child(unmet.clone()));
            let unmet = div().flex().flex_col().children(unmet);
            body = body.child(ui::fact("Missing on the gateway’s computer", unmet, cx));
        }
        if !self.skill.expects_env.is_empty() {
            let names = SharedString::from(self.skill.expects_env.join(", "));
            body = body.child(ui::fact(
                "Environment variables it expects, which tools never get",
                names,
                cx,
            ));
        }
        if let Some(report) = &self.skill.failure {
            body = body.child(ui::problem("It cannot be read", report, cx));
        }
        if let Some(text) = &self.text {
            let files: Vec<Div> = text.files.iter().map(|file| self.file(file, cx)).collect();
            let main = ui::code(text.text.clone(), cx)
                .id("skill-text")
                .max_h(px(420.))
                .overflow_y_scroll();
            body = body
                .child(audit::findings(&text.audit, cx))
                .child(ui::fact("SKILL.md", main, cx))
                .when(!files.is_empty(), |body| {
                    let files = div().flex().flex_col().children(files);
                    body.child(ui::fact("Its other files", files, cx))
                });
        } else if self.busy {
            body = body.child(ui::muted("Reading…", cx));
        }
        let failure = self.failure.as_ref();
        body.children(failure.map(|(what, report)| ui::problem(what, report, cx)))
            .child(self.footer(cx))
    }
}
