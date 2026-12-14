use serde_json::{Value, json};

/// The peer name a SendMessage call is addressed to, without a trailing ` [ref]`.
pub fn send_target(input: &str) -> Option<String> {
    let input: Value = serde_json::from_str(input).ok()?;
    let to = input.get("tool_input")?.get("to")?.as_str()?.trim();
    let to = strip_reference(to);
    if to.is_empty() {
        return None;
    }
    Some(to.to_string())
}

fn strip_reference(to: &str) -> &str {
    let Some(inner) = to.strip_suffix(']') else {
        return to;
    };
    let Some((name, reference)) = inner.rsplit_once(" [") else {
        return to;
    };
    if reference.is_empty() {
        return to;
    }
    for character in reference.chars() {
        if !character.is_ascii_hexdigit() {
            return to;
        }
    }
    name
}

/// The PostToolUse answer for ListAgents that names the parked sessions, or nothing when none is parked.
pub fn list_context(names: &[String]) -> Option<String> {
    if names.is_empty() {
        return None;
    }
    let mut quoted = Vec::new();
    for name in names {
        quoted.push(Value::String(name.clone()).to_string());
    }
    let context = format!(
        "claude-siesta parked these sessions to save memory, so ListAgents does not show them. A SendMessage to one of these names wakes it first, which takes a few seconds: {}",
        quoted.join(", ")
    );
    let output = json!({
        "hookSpecificOutput": {
            "hookEventName": "PostToolUse",
            "additionalContext": context,
        }
    });
    Some(output.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEND: &str = include_str!("../tests/fixtures/hook-send.json");

    #[test]
    fn target_from_send_message_fixture() {
        assert_eq!(send_target(SEND), Some("glitch-dev".to_string()));
    }

    #[test]
    fn reference_suffix_is_stripped() {
        let input = SEND.replace(r#""to":"glitch-dev""#, r#""to":"glitch-dev [a5d2f1]""#);
        assert_eq!(send_target(&input), Some("glitch-dev".to_string()));
    }

    #[test]
    fn bracketed_text_that_is_not_a_reference_stays() {
        let input = SEND.replace(r#""to":"glitch-dev""#, r#""to":"Ревью PR [draft]""#);
        assert_eq!(send_target(&input), Some("Ревью PR [draft]".to_string()));
    }

    #[test]
    fn non_ascii_name_is_kept() {
        let input = SEND.replace(r#""to":"glitch-dev""#, r#""to":"Онбординг по тикету Y137""#);
        assert_eq!(
            send_target(&input),
            Some("Онбординг по тикету Y137".to_string())
        );
    }

    #[test]
    fn no_target() {
        assert_eq!(
            send_target(r#"{"tool_name":"ListAgents","tool_input":{}}"#),
            None
        );
        assert_eq!(send_target(r#"{"tool_input":{"to":"  "}}"#), None);
        assert_eq!(send_target(r#"{"tool_input":{"to":7}}"#), None);
        assert_eq!(send_target("not json"), None);
        assert_eq!(send_target(""), None);
    }

    #[test]
    fn list_context_names_every_parked_session() {
        let output = list_context(&["glitch-dev".to_string(), "Промпты".to_string()]).unwrap();
        let output: Value = serde_json::from_str(&output).unwrap();
        let output = &output["hookSpecificOutput"];
        assert_eq!(output["hookEventName"], "PostToolUse");
        let context = output["additionalContext"].as_str().unwrap();
        assert!(
            context.ends_with(r#": "glitch-dev", "Промпты""#),
            "{context}"
        );
        assert!(context.contains("SendMessage"), "{context}");
    }

    #[test]
    fn list_context_keeps_a_name_with_a_comma_whole() {
        let output = list_context(&["Teams web, audio".to_string(), "esp32".to_string()]).unwrap();
        let output: Value = serde_json::from_str(&output).unwrap();
        let context = output["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap();
        assert!(
            context.ends_with(r#": "Teams web, audio", "esp32""#),
            "{context}"
        );
    }

    #[test]
    fn nothing_parked_gives_no_output() {
        assert_eq!(list_context(&[]), None);
    }
}
