//! General: the defaults of new conversations and what each mode starts with.
use super::{Driver, answering, open, words};
use crate::places::{Place, Section};
use crate::sample::Sample;
use a206_core::{Capability, Command, Mode, Reply, Settings, ToolBudget};
use gpui_kit::TestAppContext;

const GENERAL: Place = Place::Settings(Section::General);

fn general(cx: &mut TestAppContext) -> Driver<'_> {
    saving(Sample::new(), cx)
}

/// The page on a gateway that takes what it is sent.
fn saving(mut sample: Sample, cx: &mut TestAppContext) -> Driver<'_> {
    answering(&mut sample, |command| {
        matches!(command, Command::SaveSettings(_)).then_some(Reply::Ok)
    });
    open(sample, GENERAL, cx)
}

impl Driver<'_> {
    /// What a click on Save sends.
    pub(super) fn save(&mut self) -> Settings {
        self.click("Save");
        match self.sent_once() {
            Command::SaveSettings(settings) => *settings,
            other => panic!("{other:?}"),
        }
    }

    /// Replace what the field `label` holds.
    pub(super) fn rewrite(&mut self, label: &'static str, text: &str) {
        self.click(label);
        self.press("secondary-a");
        self.paste(text);
    }
}

#[gpui_kit::test]
fn new_conversations_get_the_limits_and_no_model(cx: &mut TestAppContext) {
    let mut driver = general(cx);
    driver.click("Change…");
    driver.rewrite("Model calls a run", &(ToolBudget::MAX + 1).to_string());
    driver.click("Save");
    assert_eq!(driver.sent(), [], "more than the gateway takes");
    driver.rewrite("Model calls a run", "12");
    driver.rewrite("Tool calls a run", "0");
    driver.click("Save");
    assert_eq!(driver.sent(), [], "the gateway takes no such default");
    driver.rewrite("Tool calls a run", "3");
    driver.rewrite("Tokens a run", "5000");
    driver.click("Provider");
    driver.click("menu:Chosen in each conversation");
    let saved = driver.save();
    assert_eq!(saved.default_model, None);
    assert_eq!(
        saved.default_tool_budget,
        ToolBudget {
            rounds: 12,
            tool_calls: 3,
            tokens: Some(5000)
        }
    );
}

#[gpui_kit::test]
fn no_model_can_be_chosen_again_after_a_provider(cx: &mut TestAppContext) {
    let mut sample = Sample::new();
    sample.snapshot.settings.default_model = None;
    let mut driver = saving(sample, cx);
    driver.click("Change…");
    driver.click("Provider");
    driver.click("menu:Work account");
    // The gateway was asked for its models.
    driver.sent();
    driver.click("Save");
    assert_eq!(driver.sent(), [], "one of its models is not chosen yet");
    driver.click("Provider");
    driver.click("menu:Chosen in each conversation");
    assert_eq!(driver.save().default_model, None);
}

#[gpui_kit::test]
fn a_mode_keeps_its_words_and_forgets_usual_permissions(cx: &mut TestAppContext) {
    let mut driver = general(cx);
    let of = |settings: &Settings| {
        let mut prompts = settings.prompts.iter();
        prompts.find(|p| p.mode == Mode::Code).unwrap().clone()
    };
    driver.click("mode:Code");
    let text = words();
    driver.rewrite("Instructions", &text);
    let run: &'static str = format!("Permissions: {}", Capability::Execute.label()).leak();
    driver.click(run);
    let saved = driver.save();
    let entry = of(&saved);
    assert_eq!(entry.prompt, text);
    let mut granted = Mode::Code.default_capabilities();
    granted.remove(&Capability::Execute);
    assert_eq!(entry.default_capabilities, Some(granted));
    driver.snapshot(|snapshot| snapshot.settings = saved);
    driver.settle();

    driver.click("mode:Code");
    driver.click("Restore the original");
    let saved = driver.save();
    let entry = of(&saved);
    assert_eq!(entry.prompt, Mode::Code.default_prompt());
    assert_eq!(
        entry.default_capabilities, None,
        "the usual ones may change"
    );
}
