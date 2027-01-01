//! Which of the two desktop apps a command opens: the one gpui draws, or the
//! earlier one in the system's web view.

#[derive(clap::Args, Debug, Default, Clone, Copy)]
pub struct Drawn {
    /// Open the earlier app, drawn by the system's web view.
    #[arg(long, conflicts_with = "gpui")]
    webview: bool,
    /// What opens without it too. Launchers that earlier builds made pass it.
    #[arg(long, hide = true)]
    gpui: bool,
}

impl Drawn {
    /// Whether gpui draws it: unless the web view is asked for, or is all
    /// that this build has.
    pub fn by_gpui(self) -> bool {
        let only_webview = cfg!(feature = "desktop") && !cfg!(feature = "gpui");
        self.gpui || !(self.webview || only_webview)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct Alone {
        #[command(flatten)]
        drawn: Drawn,
    }

    fn by_gpui(args: &[&str]) -> Option<bool> {
        let args = std::iter::once("agent206").chain(args.iter().copied());
        let parsed = Alone::try_parse_from(args).ok()?;
        Some(parsed.drawn.by_gpui())
    }

    #[test]
    fn gpui_draws_the_app_unless_the_web_view_is_asked_for() {
        let has_only_webview = cfg!(feature = "desktop") && !cfg!(feature = "gpui");
        assert_eq!(by_gpui(&[]), Some(!has_only_webview));
        assert_eq!(by_gpui(&["--gpui"]), Some(true));
        assert_eq!(by_gpui(&["--webview"]), Some(false));
        assert_eq!(by_gpui(&["--webview", "--gpui"]), None);
    }
}
