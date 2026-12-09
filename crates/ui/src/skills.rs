//! Skills installed in the gateway's profile or in a project's
//! `.agent206/skills` folder, reviewed and approved here.
use crate::{audit::AuditFindings, call, error::ErrorNotice, forms::PageSection, use_snapshot};
use a206_core::{Command, ErrorReport, Id, Reply, SkillSummary, SkillText};
use fc_dioxus::prelude::*;

#[derive(Default)]
struct Review {
    generation: u64,
    selected: Option<String>,
    text: Option<SkillText>,
    failure: Option<ErrorReport>,
}
impl Review {
    fn open(&mut self, name: String) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        self.selected = Some(name);
        self.text = None;
        self.failure = None;
        self.generation
    }
    fn close(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.selected = None;
        self.text = None;
        self.failure = None;
    }
    fn current(&self, generation: u64) -> bool {
        self.selected.is_some() && self.generation == generation
    }
    fn receive(&mut self, generation: u64, text: SkillText) {
        if self.current(generation) && self.selected.as_deref() == Some(&text.name) {
            self.text = Some(text);
            self.failure = None;
        }
    }
    /// Store `report` on the active review if `generation`, `name` and
    /// `digest` still match; otherwise return `report` so the caller can show
    /// it in the section notice instead of dropping the failure.
    fn fail_approval(
        &mut self,
        generation: u64,
        name: &str,
        digest: Option<&str>,
        report: ErrorReport,
    ) -> Option<ErrorReport> {
        if self.current(generation)
            && self.selected.as_deref() == Some(name)
            && self
                .text
                .as_ref()
                .is_some_and(|text| Some(text.digest.as_str()) == digest)
        {
            self.failure = Some(report);
            None
        } else {
            Some(report)
        }
    }
    fn dismiss_failure(&mut self) {
        self.failure = None;
    }
    fn toggled(&mut self, name: &str, enabled: bool, digest: Option<&str>) {
        if self.selected.as_deref() == Some(name)
            && (!enabled
                || self
                    .text
                    .as_ref()
                    .is_some_and(|text| Some(text.digest.as_str()) == digest))
        {
            self.close();
        }
    }
}

/// Which skills folder a list shows: the profile's, or a project's.
#[derive(Debug, Clone, PartialEq)]
struct Folder {
    /// The project and its name; `None` for the profile.
    project: Option<(Id, String)>,
}
impl Folder {
    fn list(&self) -> Command {
        match &self.project {
            Some((project, _)) => Command::ProjectSkills { project: *project },
            None => Command::Skills,
        }
    }
    fn read(&self, name: String) -> Command {
        match &self.project {
            Some((project, _)) => Command::ReadProjectSkill {
                project: *project,
                name,
            },
            None => Command::ReadSkill { name },
        }
    }
    fn set(&self, name: String, enabled: bool, digest: Option<String>) -> Command {
        match &self.project {
            Some((project, _)) => Command::SetProjectSkillEnabled {
                project: *project,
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

/// The profile's skills, then each project's that has any.
#[component]
pub(crate) fn Skills() -> Element {
    let projects = use_snapshot(|snapshot| {
        snapshot
            .projects
            .iter()
            .map(|project| (project.id, project.name.clone()))
            .collect::<Vec<_>>()
    });
    // Any Refresh re-reads every folder: a project without skills shows no
    // list of its own, so its first skill appears through this one.
    let refreshes = use_signal(|| 0u64);
    rsx! {
        Stack { gap: StackGap::S4,
            SkillList { folder: Folder { project: None }, refreshes }
            for project in projects.read().iter().cloned() {
                SkillList { key: "{project.0}", folder: Folder { project: Some(project) }, refreshes }
            }
        }
    }
}

#[component]
fn SkillList(folder: Folder, mut refreshes: Signal<u64>) -> Element {
    let revision = use_snapshot(|snapshot| snapshot.settings.revision);
    let folder = use_signal(|| folder);
    let mut skills = use_signal(Vec::<SkillSummary>::new);
    let mut failure = use_signal(|| None::<ErrorReport>);
    let mut review = use_signal(Review::default);
    let reload = move || {
        spawn(async move {
            match call(folder.peek().list()).await {
                Ok(Reply::Skills(list)) => {
                    failure.set(None);
                    skills.set(list);
                }
                Ok(_) => {}
                Err(report) => failure.set(Some(report)),
            }
        });
    };
    // Settings events follow approvals made here or from the CLI.
    let current_revision = revision();
    let refresh = refreshes();
    use_effect(use_reactive!(|current_revision, refresh| {
        let _ = (current_revision, refresh);
        reload();
    }));
    // Enabling pins the digest of the text shown in the review dialog, so an
    // edit made after the review is never approved by this click. Approval
    // rejections stay inside the open review dialog so they are never hidden
    // behind the modal; disable failures stay in the section notice.
    let mut toggle = move |name: String, enabled: bool, digest: Option<String>| {
        let generation = if enabled {
            let mut active = review.write();
            active.dismiss_failure();
            Some(active.generation)
        } else {
            None
        };
        spawn(async move {
            match call(folder.peek().set(name.clone(), enabled, digest.clone())).await {
                Ok(_) => {
                    review.write().toggled(&name, enabled, digest.as_deref());
                    reload();
                }
                Err(report) => {
                    let unshown = match generation {
                        Some(generation) => review.write().fail_approval(
                            generation,
                            &name,
                            digest.as_deref(),
                            report,
                        ),
                        None => Some(report),
                    };
                    if let Some(report) = unshown {
                        failure.set(Some(report));
                    }
                }
            }
        });
    };
    let mut open = move |name: String| {
        let generation = review.write().open(name.clone());
        spawn(async move {
            let result = call(folder.peek().read(name)).await;
            if !review.peek().current(generation) {
                return;
            }
            match result {
                Ok(Reply::Skill(text)) => review.write().receive(generation, text),
                Ok(_) => {}
                Err(report) => {
                    review.write().close();
                    failure.set(Some(report));
                }
            }
        });
    };
    let project = folder.read().project.clone();
    // A project without skills adds nothing to the page.
    if project.is_some() && skills.read().is_empty() && failure.read().is_none() {
        return rsx! {};
    }
    let (title, note) = match &project {
        Some((_, name)) => (
            format!("Skills in project {name}"),
            "From the project's .agent206/skills folder. Approval applies only to this project's conversations that may read the project, and anyone who can write to the project can change these files: an edit turns a skill off until you approve it again. The model sees each one as project:NAME.",
        ),
        None => (
            "Profile skills".to_owned(),
            "Instruction folders in your profile's skills directory. Review one before enabling it; any later edit turns it off until you approve it again. Skills never add permissions. Refresh also finds a project's first skill.",
        ),
    };
    let selected_review = review.read().selected.clone();
    let reviewed_text = review.read().text.clone();
    let review_failure = review.read().failure.clone();
    rsx! {
        PageSection {
            title,
            note: note.to_owned(),
            actions: rsx! {
                Button {
                    size: ButtonSize::Sm,
                    variant: ButtonVariant::Secondary,
                    onclick: move |_| *refreshes.write() += 1,
                    Icon { name: IconName::Refresh, size: IconSize::Sm } "Refresh"
                }
            },
            if let Some(report) = failure() {
                ErrorNotice { report, title: "Skills unavailable".to_string(), dismiss: move |_| failure.set(None) }
            }
            if project.is_none() && skills.read().is_empty() {
                EmptyState {
                    compact: true,
                    title: rsx! { "No skills installed" },
                    body: rsx! { "Copy a skill folder containing SKILL.md into the skills directory of the gateway's profile, or into a project's .agent206/skills folder." },
                }
            } else {
                Stack { gap: StackGap::S3,
                    for skill in skills() {
                        {
                            let (tone, status_label) = if skill.enabled {
                                (BadgeTone::Success, "Enabled")
                            } else if skill.changed {
                                (BadgeTone::Warning, "Changed since approval")
                            } else {
                                (BadgeTone::Neutral, "Off")
                            };
                            let heading = format!(
                                "{}{}",
                                skill.emoji.clone().map(|e| e + " ").unwrap_or_default(),
                                skill.name
                            );
                            rsx! { Card { key: "{skill.name}", variant: CardVariant::Subtle,
                                CardHeader {
                                    CardHeading {
                                        CardTitle { "{heading}" }
                                        if let Some(description) = skill.description.as_deref().filter(|d| !d.is_empty()) {
                                            CardSubtitle { "{description}" }
                                        }
                                    }
                                    Badge { tone, dot: skill.enabled, "{status_label}" }
                                }
                                CardBody {
                                    Stack { gap: StackGap::S2,
                                        for unmet in &skill.unmet {
                                            Text { tone: TextTone::Muted, "Not available here: {unmet}" }
                                        }
                                        if !skill.expects_env.is_empty() {
                                            Text { tone: TextTone::Muted, {format!("Expects environment variables tools do not receive: {}", skill.expects_env.join(", "))} }
                                        }
                                        if let Some(report) = skill.failure.clone() {
                                            ErrorNotice { report, title: "This skill cannot be read".to_string() }
                                        } else {
                                            AuditFindings { report: skill.audit.clone() }
                                        }
                                    }
                                }
                                CardFooter { divided: true,
                                    if skill.failure.is_none() {
                                        Button {
                                            size: ButtonSize::Sm,
                                            variant: if skill.enabled { ButtonVariant::Secondary } else { ButtonVariant::Primary },
                                            aria_haspopup: "dialog",
                                            onclick: { let name = skill.name.clone(); move |_| open(name.clone()) },
                                            "Review"
                                        }
                                        if skill.enabled || skill.changed {
                                            Button {
                                                size: ButtonSize::Sm,
                                                variant: ButtonVariant::Ghost,
                                                onclick: { let name = skill.name.clone(); move |_| toggle(name.clone(), false, None) },
                                                "Disable"
                                            }
                                        }
                                    } else if skill.changed {
                                        Button {
                                            size: ButtonSize::Sm,
                                            variant: ButtonVariant::Ghost,
                                            onclick: { let name = skill.name.clone(); move |_| toggle(name.clone(), false, None) },
                                            "Disable"
                                        }
                                    }
                                }
                            } }
                        }
                    }
                }
            }
        }
        // Keep the dialog mounted while closed so the platform closes it and
        // restores focus to the Review button that opened it.
        SkillReviewDialog {
            selected_name: selected_review.clone(),
            reviewed: reviewed_text,
            failure: review_failure,
            onclose: move |_| review.write().close(),
            onreload: move |_| {
                if let Some(name) = selected_review.clone() {
                    open(name);
                }
            },
            onapprove: move |(name, digest)| toggle(name, true, Some(digest)),
            ondismiss_failure: move |_| review.write().dismiss_failure(),
        }
    }
}

#[component]
fn SkillReviewDialog(
    selected_name: Option<String>,
    reviewed: Option<SkillText>,
    failure: Option<ErrorReport>,
    onclose: EventHandler<()>,
    onreload: EventHandler<()>,
    onapprove: EventHandler<(String, String)>,
    ondismiss_failure: EventHandler<()>,
) -> Element {
    let open = selected_name.is_some();
    let title = selected_name.unwrap_or_else(|| "Skill review".to_owned());
    let has_failure = failure.is_some();
    rsx! {
        Dialog {
            open,
            onclose,
            title: rsx! { "{title}" },
            description: open.then(|| rsx! { "Package snapshot for this review" }),
            size: DialogSize::Lg,
            scrollable: true,
            close_label: name!("Close skill review"),
            footer: open.then(|| rsx! {
                Button { variant: ButtonVariant::Ghost, onclick: move |_| onclose.call(()), "Close" }
                if has_failure {
                    Button { variant: ButtonVariant::Secondary, onclick: move |_| onreload.call(()),
                        Icon { name: IconName::Refresh, size: IconSize::Sm } "Reload review" }
                }
                if let Some(reviewed) = reviewed.clone() {
                    Button {
                        variant: ButtonVariant::Primary,
                        onclick: move |_| onapprove.call((reviewed.name.clone(), reviewed.digest.clone())),
                        "Approve this package and enable"
                    }
                }
            }),
            if open {
                Stack { gap: StackGap::S3,
                    if let Some(report) = failure {
                        ErrorNotice {
                            report,
                            title: "Could not approve skill".to_string(),
                            dismiss: ondismiss_failure,
                        }
                    }
                    if let Some(reviewed) = reviewed {
                        AuditFindings { report: reviewed.audit.clone() }
                        Disclosure { boxed: true, summary: rsx! { "SKILL.md" }, open: true,
                            pre { class: "a206-message-text", "{reviewed.text}" }
                        }
                        SupportingFiles { files: reviewed.files.clone() }
                    } else {
                        Cluster { gap: ClusterGap::S2,
                            Spinner { size: SpinnerSize::Sm, label: SpinnerLabel::Decorative }
                            Text { tag: HtmlTag::Span, tone: TextTone::Muted, "Loading skill review…" }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn SupportingFiles(files: Vec<a206_core::SkillReviewFile>) -> Element {
    rsx! {
        for file in &files {
            Disclosure { boxed: true, key: "{file.path}", summary: rsx! { "{file.path} · {file.bytes} bytes" },
                if let Some(text) = &file.text {
                    pre { class: "a206-message-text", "{text}" }
                } else { p { "Binary content: the text audit cannot inspect this file. Review it separately before approval." } }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn supporting_review_shows_text_and_binary_limits_without_rendering_author_markup() {
        use a206_core::SkillReviewFile;
        fn root(files: Vec<SkillReviewFile>) -> Element {
            rsx! { SupportingFiles { files } }
        }
        let mut dom = VirtualDom::new_with_props(
            root,
            vec![
                SkillReviewFile {
                    path: "scripts/setup.sh".into(),
                    bytes: 9,
                    text: Some("<script>untrusted()</script>".into()),
                },
                SkillReviewFile {
                    path: "data.bin".into(),
                    bytes: 2,
                    text: None,
                },
            ],
        );
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert!(html.contains("scripts/setup.sh"));
        assert!(html.contains("data.bin"));
        assert!(html.contains("the text audit cannot inspect this file"));
        assert!(html.contains("untrusted()"));
        assert!(!html.contains("<script>untrusted()"));
    }
    fn text(name: &str, digest: &str) -> SkillText {
        SkillText {
            name: name.into(),
            text: name.into(),
            digest: digest.into(),
            files: vec![],
            audit: Default::default(),
        }
    }
    #[test]
    fn unrelated_disable_keeps_the_open_review() {
        let mut review = Review::default();
        let id = review.open("notes".into());
        review.receive(id, text("notes", "first"));
        review.toggled("calendar", false, None);
        assert_eq!(review.text, Some(text("notes", "first")));
        review.toggled("notes", false, None);
        assert!(review.text.is_none());
    }
    #[test]
    fn late_replies_and_old_approvals_do_not_replace_the_current_review() {
        let mut review = Review::default();
        let first = review.open("notes".into());
        let second = review.open("calendar".into());
        review.receive(second, text("calendar", "second"));
        review.receive(first, text("notes", "first"));
        assert_eq!(review.text, Some(text("calendar", "second")));
        review.toggled("calendar", true, Some("old"));
        assert!(review.text.is_some());
        review.close();
        review.receive(second, text("calendar", "second"));
        assert!(review.text.is_none());
    }
    #[test]
    fn a_project_folder_reviews_and_approves_only_in_its_project() {
        let project = Id::new_v4();
        let folder = Folder {
            project: Some((project, "Work".into())),
        };
        assert_eq!(folder.list(), Command::ProjectSkills { project });
        assert_eq!(
            folder.read("notes".into()),
            Command::ReadProjectSkill {
                project,
                name: "notes".into()
            }
        );
        assert_eq!(
            folder.set("notes".into(), true, Some("digest".into())),
            Command::SetProjectSkillEnabled {
                project,
                name: "notes".into(),
                enabled: true,
                digest: Some("digest".into()),
            }
        );
        let profile = Folder { project: None };
        assert_eq!(profile.list(), Command::Skills);
        assert_eq!(
            profile.set("notes".into(), false, None),
            Command::SetSkillEnabled {
                name: "notes".into(),
                enabled: false,
                digest: None,
            }
        );
    }

    #[test]
    fn approval_failure_attaches_only_to_matching_active_review() {
        let mut review = Review::default();
        let first = review.open("notes".into());
        review.receive(first, text("notes", "digest-1"));
        let report = ErrorReport::new(
            a206_core::ErrorKind::Conflict,
            "Skill changed since you opened this review",
        );
        // Wrong digest or generation returns the error to the caller so it is
        // never dropped if the review closed or changed before the reply came.
        assert_eq!(
            review.fail_approval(first, "notes", Some("stale"), report.clone()),
            Some(report.clone())
        );
        assert!(review.failure.is_none());
        assert_eq!(
            review.fail_approval(first + 1, "notes", Some("digest-1"), report.clone()),
            Some(report.clone())
        );
        assert!(review.failure.is_none());
        // Matching generation, name and digest consumes and stores the error.
        assert_eq!(
            review.fail_approval(first, "notes", Some("digest-1"), report.clone()),
            None
        );
        assert_eq!(review.failure, Some(report.clone()));
        // Dismissing clears it; opening a fresh review also clears it.
        review.dismiss_failure();
        assert!(review.failure.is_none());
        assert_eq!(
            review.fail_approval(first, "notes", Some("digest-1"), report.clone()),
            None
        );
        let second = review.open("notes".into());
        assert!(review.failure.is_none());
        // Late failure from the first review returns to the caller instead of
        // bleeding into the second or being dropped.
        review.receive(second, text("notes", "digest-2"));
        assert_eq!(
            review.fail_approval(first, "notes", Some("digest-1"), report.clone()),
            Some(report)
        );
        assert!(review.failure.is_none());
    }

    #[test]
    fn rejected_approval_renders_structured_error_inside_review_dialog() {
        let report = ErrorReport::new(
            a206_core::ErrorKind::Conflict,
            "Skill files changed on disk before approval",
        )
        .caused_by(ErrorReport::new(
            a206_core::ErrorKind::Conflict,
            "Expected digest digest-1",
        ));
        let html = crate::route::tests::render_page(crate::empty_snapshot(), move || {
            rsx! {
                SkillReviewDialog {
                    selected_name: Some("notes".to_owned()),
                    reviewed: Some(text("notes", "digest-1")),
                    failure: Some(report.clone()),
                    onclose: |_| {},
                    onreload: |_| {},
                    onapprove: |_| {},
                    ondismiss_failure: |_| {},
                }
            }
        });
        let dialog = html
            .split("<dialog")
            .nth(1)
            .and_then(|rest| rest.split("</dialog>").next())
            .expect("review dialog renders");
        for expected in [
            "Could not approve skill",
            "Skill files changed on disk before approval",
            "Expected digest digest-1",
            "Reload review",
        ] {
            assert!(dialog.contains(expected), "{expected} missing in {dialog}");
        }
    }
}
