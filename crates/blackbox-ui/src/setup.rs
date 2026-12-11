//! Setup commands for the Integrations page, built from the recorder's real
//! address, project and executable. Kept free of the DOM so they are tested.
// Native builds compile this module only for its tests.
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

/// Quote `text` for a POSIX shell, so paths with spaces or `$` stay intact.
pub fn quote(text: &str) -> String {
    if !text.is_empty()
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/._-:@+=,".contains(&b))
    {
        return text.to_owned();
    }
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// Register Blackbox's MCP server with Claude Code for `project`.
pub fn claude_mcp(executable: &str, project: &str) -> String {
    format!(
        "cd {project_q} && claude mcp add --scope local --transport stdio blackbox -- {exe} mcp --project {project_q}",
        project_q = quote(project),
        exe = quote(executable),
    )
}

/// Run Claude Code with its API traffic going through the recorder.
pub fn claude_proxy(origin: &str) -> String {
    format!("ANTHROPIC_BASE_URL={origin}/anthropic claude")
}

pub fn openai_base(origin: &str) -> String {
    format!("{origin}/openai/v1")
}

pub fn llama_base(origin: &str) -> String {
    format!("{origin}/llama/v1")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_are_quoted_only_when_needed() {
        assert_eq!(quote("/home/me/project"), "/home/me/project");
        assert_eq!(quote("/home/me/my project"), "'/home/me/my project'");
        assert_eq!(quote("/tmp/it's $HOME"), r"'/tmp/it'\''s $HOME'");
        assert_eq!(quote(""), "''");
    }

    #[test]
    fn commands_use_the_real_addresses() {
        assert_eq!(
            claude_mcp("/opt/blackbox", "/work/my app"),
            "cd '/work/my app' && claude mcp add --scope local --transport stdio blackbox -- /opt/blackbox mcp --project '/work/my app'"
        );
        assert_eq!(
            claude_proxy("http://127.0.0.1:8787"),
            "ANTHROPIC_BASE_URL=http://127.0.0.1:8787/anthropic claude"
        );
        assert_eq!(
            openai_base("http://127.0.0.1:9000"),
            "http://127.0.0.1:9000/openai/v1"
        );
        assert_eq!(
            llama_base("http://127.0.0.1:9000"),
            "http://127.0.0.1:9000/llama/v1"
        );
    }
}
