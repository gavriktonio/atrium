//! Versioned prompt templates, compiled in from `crates/ai/prompts/`.

/// A prompt template: `{{name}}` placeholders in `system` and `user`.
#[derive(Debug, Clone, Copy)]
pub struct Template {
    pub id: &'static str,
    pub system: &'static str,
    pub user: &'static str,
}

pub const GUESS_TASK_PROPERTIES_V1: Template = Template {
    id: "guess_task_properties/v1",
    system: include_str!("../prompts/guess_task_properties/v1/system.md"),
    user: include_str!("../prompts/guess_task_properties/v1/user.md"),
};

/// v2: assignees come only from the chosen project's assignable people.
pub const GUESS_TASK_PROPERTIES_V2: Template = Template {
    id: "guess_task_properties/v2",
    system: include_str!("../prompts/guess_task_properties/v2/system.md"),
    user: include_str!("../prompts/guess_task_properties/v2/user.md"),
};

/// Email (ADR 0033): one label for mail the scorer isn't sure of.
pub const EMAIL_TRIAGE_V1: Template = Template {
    id: "email_triage/v1",
    system: include_str!("../prompts/email_triage/v1/system.md"),
    user: include_str!("../prompts/email_triage/v1/user.md"),
};

/// Email (ADR 0033): one item per thing an actionable email asks.
pub const EMAIL_EXTRACT_V1: Template = Template {
    id: "email_extract/v1",
    system: include_str!("../prompts/email_extract/v1/system.md"),
    user: include_str!("../prompts/email_extract/v1/user.md"),
};

/// v2: with the user's feedback on similar emails (ADR 0034).
pub const EMAIL_TRIAGE_V2: Template = Template {
    id: "email_triage/v2",
    system: include_str!("../prompts/email_triage/v2/system.md"),
    user: include_str!("../prompts/email_triage/v2/user.md"),
};

/// v2: with the user's feedback on similar emails (ADR 0034).
pub const EMAIL_EXTRACT_V2: Template = Template {
    id: "email_extract/v2",
    system: include_str!("../prompts/email_extract/v2/system.md"),
    user: include_str!("../prompts/email_extract/v2/user.md"),
};

pub const ALL: &[Template] = &[
    GUESS_TASK_PROPERTIES_V1,
    GUESS_TASK_PROPERTIES_V2,
    EMAIL_TRIAGE_V1,
    EMAIL_EXTRACT_V1,
    EMAIL_TRIAGE_V2,
    EMAIL_EXTRACT_V2,
];

pub fn get(id: &str) -> Option<&'static Template> {
    ALL.iter().find(|t| t.id == id)
}

/// Replaces `{{name}}` with the value for `name`. Unknown placeholders are
/// left as they are, so a missing variable shows up in the prompt.
pub fn render(text: &str, vars: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        match after.find("}}") {
            Some(end) => {
                let name = after[..end].trim();
                match vars.iter().find(|(k, _)| *k == name) {
                    Some((_, v)) => out.push_str(v),
                    None => out.push_str(&rest[start..start + 2 + end + 2]),
                }
                rest = &after[end + 2..];
            }
            None => {
                out.push_str(&rest[start..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_placeholders() {
        assert_eq!(
            render("a {{x}} b {{ y }} {{z}}", &[("x", "1"), ("y", "2")]),
            "a 1 b 2 {{z}}"
        );
    }

    #[test]
    fn templates_have_versioned_ids() {
        for t in ALL {
            assert!(t.id.contains("/v"), "{}", t.id);
            assert!(!t.system.is_empty() && !t.user.is_empty());
        }
        assert!(get("guess_task_properties/v1").is_some());
        assert!(get("guess_task_properties/v2").is_some());
    }
}
