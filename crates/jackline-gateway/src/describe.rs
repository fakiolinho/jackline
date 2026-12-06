//! `jackline-gateway describe`: the limits a scope works under, as a short
//! note for the model's system prompt. A model that knows its limits plans
//! around them instead of probing them.

use anyhow::Result;

use crate::config::Config;
use crate::scope::Scope;

fn dollars(micros: u64) -> String {
    format!("${:.2}", micros as f64 / 1e6)
}

/// The note for `scope`, with the policy a request would get (or `policy`).
pub fn describe(config: &Config, scope: &Scope, policy: Option<&str>) -> Result<String> {
    let mut lines: Vec<String> = Vec::new();
    lines.push(format!(
        "You work through a Jackline gateway as {}. It checks every model call and tool call before it happens.",
        scope.as_string()
    ));
    // The note is the same in shadow mode: telling the model nothing is
    // refused yet would invite it to probe, and shadow mode should see the
    // behaviour enforcing will.

    // Budgets, from the most general scope to the most specific.
    let mut limits: Vec<String> = Vec::new();
    for (n, prefix) in scope.prefixes() {
        for rule in config
            .budgets
            .iter()
            .filter(|r| r.pattern.matches_prefix(scope, n))
        {
            let whose = if prefix == scope.as_string() {
                "this task".to_string()
            } else {
                prefix.clone()
            };
            if let Some(v) = rule.usd_micros {
                limits.push(format!("{} in total for {whose}", dollars(v)));
            }
            if let Some(v) = rule.usd_micros_per_day {
                limits.push(format!("{} a day for {whose}", dollars(v)));
            }
            if let Some(v) = rule.steps {
                limits.push(format!("{v} model calls for {whose}"));
            }
            if let Some(v) = rule.calls_per_minute {
                limits.push(format!("{v} model calls a minute for {whose}"));
            }
            if let Some(v) = rule.seconds {
                limits.push(format!("{v} seconds from {whose}'s first model call"));
            }
        }
    }
    if limits.is_empty() {
        lines.push("No budget limits apply.".into());
    } else {
        lines.push(format!("Budget: at most {}.", limits.join("; ")));
        lines.push(
            "Each call's worst-case cost is counted before it's sent, so a long answer near the end of the budget can be refused. Keep answers and tool output short, and finish the task before the budget runs out."
                .into(),
        );
        if config.refusals.budget == crate::config::BudgetRefusal::Message {
            lines.push(
                "When a limit is reached, the reply is a short note saying which one instead of an answer; the task ends there."
                    .into(),
            );
        }
    }

    match config
        .policies
        .select(policy, scope)
        .map_err(anyhow::Error::msg)?
    {
        Some(p) => lines.extend(p.sentences()),
        None => lines.push("No tool policy applies.".into()),
    }
    lines.push(
        "A blocked tool call is replaced by a note saying why; other calls aren't affected, so continue the task another way if you can. If a limit stops the task, say what's done and what's left."
            .into(),
    );
    Ok(lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Mode;

    fn config() -> Config {
        Config::parse(
            r#"
            mode = "enforce"
            journal = "j.db"
            default_policy = "coder"
            [upstream]
            base_url = "https://api.openai.com/v1"
            [[budget]]
            scope = "agents"
            usd_per_day = 100.0
            [[budget]]
            scope = "agents/task:*"
            usd = 5.0
            steps = 200
            [policy.coder]
            allow_tools = ["read_file", "write_file", "search_web", "send_email"]
            no_flow = [["secret:*", "send_email"]]
            [policy.coder.tool.send_email]
            requires_trusted = true
            [policy.coder.tool.write_file]
            args.path = { pattern = "src/.*", required = true }
            "#,
        )
        .unwrap()
    }

    #[test]
    fn the_note_covers_every_limit_and_stays_short() {
        let scope = Scope::parse("agents/task:7").unwrap();
        let text = describe(&config(), &scope, None).unwrap();
        insta_like(&text);
        let words = text.split_whitespace().count();
        assert!(words < 250, "{words} words:\n{text}");
    }

    /// The exact text, so a change to it is a deliberate one.
    fn insta_like(text: &str) {
        let expected = "You work through a Jackline gateway as agents/task:7. It checks every model call and tool call before it happens.
Budget: at most $100.00 a day for agents; $5.00 in total for this task; 200 model calls for this task.
Each call's worst-case cost is counted before it's sent, so a long answer near the end of the budget can be refused. Keep answers and tool output short, and finish the task before the budget runs out.
You may call these tools: read_file, search_web, send_email, write_file. Calls to other tools are blocked.
send_email is blocked once untrusted tool output (web pages, emails, documents) is in the conversation, unless the user endorses it.
write_file: path must be in the expected format, required.
Data labelled secret:* may not be sent to send_email.
A blocked tool call is replaced by a note saying why; other calls aren't affected, so continue the task another way if you can. If a limit stops the task, say what's done and what's left.";
        assert_eq!(text, expected);
    }

    #[test]
    fn time_limits_and_message_refusals_are_described() {
        let mut text = String::from(
            r#"
            mode = "enforce"
            journal = "j.db"
            [upstream]
            base_url = "https://api.openai.com/v1"
            [refusals]
            budget = "message"
            [[budget]]
            scope = "agents/task:*"
            seconds = 600
            "#,
        );
        text.push('\n');
        let c = Config::parse(&text).unwrap();
        let note = describe(&c, &Scope::parse("agents/task:3").unwrap(), None).unwrap();
        assert!(
            note.contains("600 seconds from this task's first model call"),
            "{note}"
        );
        assert!(note.contains("a short note saying which one"), "{note}");
    }

    #[test]
    fn shadow_mode_reads_the_same_and_no_limits_are_said_plainly() {
        let scope = Scope::parse("agents/task:7").unwrap();
        let mut c = config();
        let enforce = describe(&c, &scope, None).unwrap();
        c.mode = Mode::Shadow;
        assert_eq!(describe(&c, &scope, None).unwrap(), enforce);
        let text = describe(&c, &Scope::parse("elsewhere").unwrap(), Some("coder")).unwrap();
        assert!(text.contains("No budget limits apply."));
        assert!(describe(&c, &Scope::parse("x").unwrap(), Some("nope")).is_err());
    }
}
