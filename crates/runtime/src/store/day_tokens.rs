//! Tokens each agent used on each project today (AUTH-052). Every model
//! response a run of an agent's conversation, or of a helper under one,
//! reports is added to the agent's count on the conversation's project
//! for the day it was reported. A response that left its token figures
//! out cannot be measured, and marks the day as unmeasured: with a daily
//! budget set, the agent starts no more runs there that day (as AUTH-051
//! fails a run that cannot be measured). Only the current day is kept.
use super::{Result, Store};
use a206_core::{Id, Usage};
use rusqlite::{OptionalExtension, params};

pub(super) const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS agent_day_tokens(agent TEXT NOT NULL, project TEXT NOT NULL, day TEXT NOT NULL, tokens INTEGER NOT NULL, unmeasured INTEGER NOT NULL, PRIMARY KEY(agent, project));";

/// What one agent used on one project on one day.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DayTokens {
    /// Input and output tokens every measured response reported.
    pub tokens: u64,
    /// Whether some response that day left its token figures out.
    pub unmeasured: bool,
}

impl DayTokens {
    /// Whether a day's budget of `budget` tokens is used up: reached, or
    /// not known to be short of it.
    pub fn reached(&self, budget: u64) -> bool {
        self.unmeasured || self.tokens >= budget
    }
}

impl Store {
    /// What `agent` used on `project` on `day`: nothing for a day not
    /// counted yet.
    pub fn day_tokens(&self, agent: &str, project: Id, day: &str) -> Result<DayTokens> {
        let found: Option<(i64, bool)> = self
            .db
            .query_row(
                "SELECT tokens, unmeasured FROM agent_day_tokens WHERE agent=?1 AND project=?2 AND day=?3",
                params![agent, project.to_string(), day],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        Ok(
            found.map_or_else(DayTokens::default, |(tokens, unmeasured)| DayTokens {
                tokens: u64::try_from(tokens).unwrap_or(0),
                unmeasured,
            }),
        )
    }

    /// Add one response's `usage` to `agent`'s count on `project` for
    /// `day`, starting the count afresh when the one kept is of another
    /// day.
    pub fn add_day_tokens(&self, agent: &str, project: Id, day: &str, usage: &Usage) -> Result<()> {
        let (tokens, unmeasured) = match (usage.input_tokens, usage.output_tokens) {
            (Some(input), Some(output)) => (input.saturating_add(output), false),
            _ => (0, true),
        };
        let tokens = i64::try_from(tokens).unwrap_or(i64::MAX);
        self.db.execute(
            "INSERT INTO agent_day_tokens(agent, project, day, tokens, unmeasured) VALUES(?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(agent, project) DO UPDATE SET
                tokens = CASE WHEN day = excluded.day THEN min(tokens + excluded.tokens, 9223372036854775807) ELSE excluded.tokens END,
                unmeasured = CASE WHEN day = excluded.day THEN unmeasured OR excluded.unmeasured ELSE excluded.unmeasured END,
                day = excluded.day",
            params![agent, project.to_string(), day, tokens, unmeasured],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usage(input: Option<u64>, output: Option<u64>) -> Usage {
        Usage {
            input_tokens: input,
            output_tokens: output,
            cost: None,
        }
    }

    #[test]
    fn a_day_counts_its_own_responses_and_starts_afresh_the_next() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path()).unwrap();
        let (project, other) = (Id::new_v4(), Id::new_v4());
        assert_eq!(
            store.day_tokens("rae", project, "2026-12-12").unwrap(),
            DayTokens::default()
        );
        store
            .add_day_tokens("rae", project, "2026-12-12", &usage(Some(30), Some(12)))
            .unwrap();
        store
            .add_day_tokens("rae", project, "2026-12-12", &usage(Some(5), Some(3)))
            .unwrap();
        store
            .add_day_tokens("rae", other, "2026-12-12", &usage(Some(1), Some(1)))
            .unwrap();
        store
            .add_day_tokens("kit", project, "2026-12-12", &usage(Some(7), Some(7)))
            .unwrap();
        let today = store.day_tokens("rae", project, "2026-12-12").unwrap();
        assert_eq!(today.tokens, 50);
        assert!(!today.unmeasured);
        assert!(today.reached(50) && !today.reached(51));
        assert_eq!(
            store.day_tokens("rae", other, "2026-12-12").unwrap().tokens,
            2
        );
        assert_eq!(
            store
                .day_tokens("kit", project, "2026-12-12")
                .unwrap()
                .tokens,
            14
        );
        // Another day starts from what it reports alone.
        store
            .add_day_tokens("rae", project, "2026-12-13", &usage(Some(4), Some(0)))
            .unwrap();
        assert_eq!(
            store
                .day_tokens("rae", project, "2026-12-13")
                .unwrap()
                .tokens,
            4
        );
        assert_eq!(
            store.day_tokens("rae", project, "2026-12-12").unwrap(),
            DayTokens::default()
        );
    }

    #[test]
    fn a_response_without_token_figures_leaves_the_day_unmeasured() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path()).unwrap();
        let project = Id::new_v4();
        store
            .add_day_tokens("rae", project, "2026-12-12", &usage(Some(3), None))
            .unwrap();
        store
            .add_day_tokens("rae", project, "2026-12-12", &usage(Some(3), Some(4)))
            .unwrap();
        let today = store.day_tokens("rae", project, "2026-12-12").unwrap();
        assert_eq!(today.tokens, 7);
        assert!(today.unmeasured && today.reached(1_000_000));
        // The next day is measured again.
        store
            .add_day_tokens("rae", project, "2026-12-13", &usage(Some(1), Some(1)))
            .unwrap();
        assert!(
            !store
                .day_tokens("rae", project, "2026-12-13")
                .unwrap()
                .unmeasured
        );
    }
}
