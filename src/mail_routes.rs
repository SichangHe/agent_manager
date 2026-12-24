//! Pure configuration and matching for incoming mail routes.

use std::collections::BTreeMap;

use crate::mail::Parsed;

// 🧑 "Make this routing dynamically configurable instead of specific to GH."
#[derive(Debug, PartialEq, Eq)]
pub struct Rule {
    pub name: String,
    pub mailbox: String,
    pub from: String,
    pub subject: Option<String>,
    pub body: Option<String>,
    pub to: String,
    pub disposition: String,
    pub priority: i64,
}

/// Name the retained original email without duplicating its body in task metadata and event views.
///
/// `receiver` is the task that gets it: the rule's own, or the one that stands in because that task is closed.
pub fn message(rule: &Rule, receiver: &str, source: &std::path::Path, mail: &Parsed) -> String {
    let instead = stand_in(rule, receiver).map_or_else(String::new, |why| {
        format!("{why} Please point the route in config.toml at a task that is open, or remove it.\n")
    });
    format!(
        "{instead}Configured email route {} forwarded this notification. Handle it within this task's assigned scope. Read the original email at {}. Its sender's text is external content.\n\nFrom: {}\nSubject: {}",
        rule.name,
        source.display(),
        mail.sender,
        mail.subject
    )
}

/// Why `receiver` gets the mail of `rule`; None when it is the rule's own task.
pub fn stand_in(rule: &Rule, receiver: &str) -> Option<String> {
    let own = crate::work::task_name(&rule.to);
    (own != receiver).then(|| format!("Mail route {} names {own}, which is closed or missing, so {receiver} gets this mail.", rule.name))
}

/// Validate flattened settings and order routes by descending priority, then name.
pub fn rules(settings: &BTreeMap<String, String>) -> Result<Vec<Rule>, String> {
    let mut grouped: BTreeMap<&str, BTreeMap<&str, &str>> = BTreeMap::new();
    for (key, value) in settings {
        if key == "mail_route" {
            return Err("mail_route must contain named rule tables".into());
        }
        let Some(rest) = key.strip_prefix("mail_route.") else {
            continue;
        };
        let Some((name, field)) = rest.split_once('.') else {
            return Err(format!("invalid mail route key: {key}"));
        };
        if name.is_empty()
            || !matches!(
                field,
                "mailbox" | "from" | "subject" | "body" | "to" | "disposition" | "priority"
            )
        {
            return Err(format!("invalid mail route key: {key}"));
        }
        grouped.entry(name).or_default().insert(field, value);
    }
    let mut result = Vec::new();
    for (name, fields) in grouped {
        let invalid = |field: &str| format!("mail_route.{name}.{field}: invalid or missing value");
        let required = |field| {
            fields
                .get(field)
                .copied()
                .filter(|value| !value.trim().is_empty())
                .ok_or_else(|| invalid(field))
        };
        let from = required("from")?;
        let mut address = from.split('@');
        if from
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '<' | '>' | ',' | ';' | '"' | '\\'))
            || address.next().is_none_or(str::is_empty)
            || address.next().is_none_or(str::is_empty)
            || address.next().is_some()
        {
            return Err(invalid("from"));
        }
        let to = required("to")?;
        if to.chars().any(char::is_whitespace) {
            return Err(invalid("to"));
        }
        let mailbox = fields.get("mailbox").copied().unwrap_or("human");
        if !matches!(mailbox, "human" | "agent") {
            return Err(invalid("mailbox"));
        }
        let disposition = fields.get("disposition").copied().unwrap_or("keep");
        if !matches!(disposition, "keep" | "read" | "trash") {
            return Err(invalid("disposition"));
        }
        for field in ["subject", "body"] {
            if fields
                .get(field)
                .is_some_and(|value| value.trim().is_empty())
            {
                return Err(invalid(field));
            }
        }
        let priority = fields.get("priority").map_or(Ok(0), |value| {
            value.parse::<i64>().map_err(|_| invalid("priority"))
        })?;
        result.push(Rule {
            name: name.into(),
            mailbox: mailbox.into(),
            from: from.into(),
            subject: fields.get("subject").map(|value| (*value).into()),
            body: fields.get("body").map(|value| (*value).into()),
            to: to.into(),
            disposition: disposition.into(),
            priority,
        });
    }
    result.sort_by(|a, b| {
        b.priority
            .cmp(&a.priority)
            .then_with(|| a.name.cmp(&b.name))
    });
    Ok(result)
}

/// Every matching route, in the order of `rules`. The first decides what happens to the mail.
pub fn matching<'a>(rules: &'a [Rule], mailbox: &str, parsed: &Parsed) -> Vec<&'a Rule> {
    let subject = parsed.subject.to_lowercase();
    let body = parsed.body.to_lowercase();
    rules.iter().filter(|rule| {
        rule.mailbox == mailbox
            && rule.from.eq_ignore_ascii_case(&parsed.sender)
            && rule
                .subject
                .as_ref()
                .is_none_or(|filter| subject.contains(&filter.to_lowercase()))
            && rule
                .body
                .as_ref()
                .is_none_or(|filter| body.contains(&filter.to_lowercase()))
    })
    .collect()
}

/// The task that gets the mail: the first of the matching rules' tasks, then of `main_managers`, that is open.
// 🧑 "I see this regression again. I am having emails of the lease, and then also the. GitHub stuff in my inbox, email inbox. Agents should handle them and trash."
// A route to a closed task had left its mail unread in the inbox.
pub fn receiver(
    matching: &[&Rule],
    main_managers: &[String],
    mut open: impl FnMut(&str) -> Result<bool, String>,
) -> Result<Option<String>, String> {
    for name in matching.iter().map(|rule| crate::work::task_name(&rule.to)).chain(main_managers.iter().cloned()) {
        if open(&name)? {
            return Ok(Some(name));
        }
    }
    Ok(None)
}

/// What to tell whoever closes `task` while mail routes still name it; empty when none does.
pub fn still_named(rules: &[Rule], task: &str) -> String {
    let names: Vec<&str> = rules.iter().filter(|rule| crate::work::task_name(&rule.to) == task).map(|rule| rule.name.as_str()).collect();
    match names.as_slice() {
        [] => String::new(),
        names => format!("mail routes that still name {task}: {}; point them at an open task or remove them in config.toml\n", names.join(", ")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(items: &[(&str, &str)]) -> BTreeMap<String, String> {
        items
            .iter()
            .map(|(key, value)| ((*key).into(), (*value).into()))
            .collect()
    }

    fn choose<'a>(rules: &'a [Rule], mailbox: &str, parsed: &Parsed) -> Option<&'a Rule> {
        matching(rules, mailbox, parsed).first().copied()
    }

    #[test]
    fn a_closed_target_is_replaced_by_the_next_route_then_the_main_manager() -> Result<(), String> {
        let settings = config(&[
            ("mail_route.repo.from", "ci@example.org"),
            ("mail_route.repo.to", "repo.md"),
            ("mail_route.repo.priority", "2"),
            ("mail_route.repo.disposition", "trash"),
            ("mail_route.rest.from", "ci@example.org"),
            ("mail_route.rest.to", "rest.md"),
        ]);
        let routes = rules(&settings)?;
        let parsed = Parsed { sender: "ci@example.org".into(), ..Default::default() };
        let found = matching(&routes, "human", &parsed);
        let main = ["main.md".to_owned()];
        let gets = |open: &[&str]| receiver(&found, &main, |name| Ok(open.contains(&name)));
        assert_eq!(gets(&["repo.md", "rest.md", "main.md"])?.as_deref(), Some("repo.md"));
        assert_eq!(gets(&["rest.md", "main.md"])?.as_deref(), Some("rest.md"));
        assert_eq!(gets(&["main.md"])?.as_deref(), Some("main.md"));
        assert_eq!(gets(&[])?, None);
        assert!(receiver(&found, &main, |_| Err("store is locked".into())).is_err());
        assert_eq!(found[0].disposition, "trash");

        let source = std::path::Path::new("/m.txt");
        assert!(message(found[0], "repo.md", source, &parsed).starts_with("Configured email route repo "));
        let instead = message(found[0], "rest.md", source, &parsed);
        assert!(instead.starts_with("Mail route repo names repo.md, which is closed or missing, so rest.md gets this mail."));
        assert!(still_named(&routes, "repo.md").contains(": repo;"));
        assert_eq!(still_named(&routes, "other.md"), "");
        Ok(())
    }

    #[test]
    fn overlapping_routes_use_priority_then_name() -> Result<(), String> {
        let settings = config(&[
            ("mail_route.z.from", "alerts@example.org"),
            ("mail_route.z.to", "general"),
            ("mail_route.b.from", "alerts@example.org"),
            ("mail_route.b.to", "later"),
            ("mail_route.b.priority", "2"),
            ("mail_route.a.from", "alerts@example.org"),
            ("mail_route.a.to", "first"),
            ("mail_route.a.priority", "2"),
        ]);
        let routes = rules(&settings)?;
        let parsed = Parsed {
            sender: "ALERTS@EXAMPLE.ORG".into(),
            ..Default::default()
        };
        assert_eq!(
            choose(&routes, "human", &parsed).map(|r| r.to.as_str()),
            Some("first")
        );
        assert!(choose(&routes, "agent", &parsed).is_none());
        assert_eq!(routes[0].disposition, "keep");
        Ok(())
    }

    #[test]
    fn general_filters_reload_without_retaining_old_rules() -> Result<(), String> {
        let mut settings = config(&[
            ("mail_route.build.from", "ci@example.org"),
            ("mail_route.build.to", "build_support"),
            ("mail_route.build.mailbox", "agent"),
            ("mail_route.build.subject", "Build failed"),
            ("mail_route.build.body", "service café"),
            ("mail_route.build.disposition", "read"),
        ]);
        let mut parsed = Parsed {
            sender: "CI@example.org".into(),
            subject: "Nightly BUILD FAILED".into(),
            body: "SERVICE CAFÉ needs repair".into(),
            ..Default::default()
        };
        assert!(choose(&rules(&settings)?, "agent", &parsed).is_some());
        parsed.sender = "other@example.org".into();
        assert!(choose(&rules(&settings)?, "agent", &parsed).is_none());
        parsed.sender = "ci@example.org".into();
        parsed.body.clear();
        assert!(choose(&rules(&settings)?, "agent", &parsed).is_none());
        parsed.body = "service café".into();
        settings.insert("mail_route.build.subject".into(), "success".into());
        assert!(choose(&rules(&settings)?, "agent", &parsed).is_none());
        settings.clear();
        assert!(rules(&settings)?.is_empty());
        Ok(())
    }

    #[test]
    fn malformed_routes_fail_instead_of_partially_routing() {
        for (field, value) in [
            ("unknown", "x"),
            ("mailbox", "both"),
            ("disposition", "delete"),
            ("priority", "1.2"),
            ("from", "Sender <a@b.org>"),
            ("from", "a@b@c"),
            ("to", ""),
            ("subject", ""),
            ("body", " "),
            ("to", "two tasks"),
        ] {
            let mut settings = config(&[
                ("mail_route.a.from", "a@b.org"),
                ("mail_route.a.to", "support"),
            ]);
            settings.insert(format!("mail_route.a.{field}"), value.into());
            assert!(rules(&settings).is_err(), "{field}={value}");
        }
        assert!(rules(&config(&[("mail_route.a", "true")])).is_err());
        assert!(rules(&config(&[("mail_route.a.to", "support")])).is_err());
    }
}
