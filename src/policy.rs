//! Which tools may be used. Patterns look like `server.tool` and may contain `*`.
//!
//! This prevents accidents. It is not a sandbox: whether a tool is read-only is what the server
//! itself claims, and a server can do anything on its own once it runs.

use serde::Deserialize;

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Policy {
    pub read_only: bool,
    pub deny: Vec<Pattern>,
    pub allow: Vec<Pattern>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Deserialize)]
#[serde(try_from = "String")]
pub struct Pattern(String);

impl TryFrom<String> for Pattern {
    type Error = String;

    fn try_from(s: String) -> Result<Pattern, String> {
        // `delete_*` would match nothing, and a rule that silently does nothing is dangerous.
        if s.contains('.') {
            Ok(Pattern(s))
        } else {
            Err(format!("pattern {s:?} must look like \"server.tool\"; use \"*.{s}\" for every server"))
        }
    }
}

impl Pattern {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn matches(&self, server: &str, tool: &str) -> bool {
        wildcard(&self.0, &format!("{server}.{tool}"))
    }

    /// Whether the part before the first dot fits this server.
    pub fn is_for(&self, server: &str) -> bool {
        self.0.split_once('.').is_some_and(|(s, _)| wildcard(s, server))
    }
}

impl Policy {
    pub fn is_active(&self) -> bool {
        self.read_only || !self.deny.is_empty()
    }

    /// `read_only` is the server's `readOnlyHint` for the tool, `None` if the tool is not known yet.
    /// `Err` says why the tool is blocked.
    pub fn check(&self, server: &str, tool: &str, read_only: Option<bool>) -> Result<(), String> {
        if let Some(p) = self.deny.iter().find(|p| p.matches(server, tool)) {
            return Err(format!("denied by the rule {:?}", p.0));
        }
        if !self.read_only || self.allow.iter().any(|p| p.matches(server, tool)) {
            return Ok(());
        }
        match read_only {
            Some(true) => Ok(()),
            Some(false) => {
                Err("read-only mode is on and the server does not mark this tool as read-only".into())
            }
            None => Err("read-only mode is on and this tool is not in the server's tool list".into()),
        }
    }
}

/// `*` matches any run of characters, including none.
fn wildcard(pattern: &str, text: &str) -> bool {
    let mut parts = pattern.split('*');
    let first = parts.next().unwrap_or_default();
    let Some(mut rest) = text.strip_prefix(first) else { return false };
    let mut parts: Vec<&str> = parts.collect();
    let Some(last) = parts.pop() else { return rest.is_empty() };
    for p in parts {
        match rest.find(p) {
            Some(i) => rest = &rest[i + p.len()..],
            None => return false,
        }
    }
    rest.ends_with(last)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pattern(s: &str) -> Pattern {
        Pattern::try_from(s.to_owned()).unwrap()
    }

    #[test]
    fn wildcards() {
        for (p, t, want) in [
            ("a.b", "a.b", true),
            ("a.b", "a.bc", false),
            ("a.*", "a.", true),
            ("a.del*", "a.delete_x", true),
            ("*.*delete*", "gh.repo_delete_all", true),
            ("a.*_x*_y", "a.1_x2_y", true),
            ("a.x*x", "a.x", false),
            ("a.*b", "a.bab", true),
            ("A.b", "a.b", false),
        ] {
            assert_eq!(wildcard(p, t), want, "{p} {t}");
        }
        assert!(pattern("git*.x").is_for("github") && !pattern("gitlab.x").is_for("github"));
        assert!(Pattern::try_from("delete_*".to_owned()).unwrap_err().contains("\"*.delete_*\""));
    }

    #[test]
    fn deny_beats_allow_beats_read_only() {
        let p = Policy {
            read_only: true,
            deny: vec![pattern("gh.delete_*")],
            allow: vec![pattern("gh.create_issue"), pattern("gh.delete_draft"), pattern("wiki.*")],
        };
        let ok = |s, t, hint| p.check(s, t, hint).is_ok();
        assert!(ok("gh", "get", Some(true)));
        assert!(!ok("gh", "update", Some(false)));
        assert!(!ok("gh", "unknown", None));
        assert!(ok("gh", "create_issue", Some(false)));
        assert!(!ok("gh", "delete_draft", Some(true)), "deny wins");
        assert!(ok("wiki", "write", None));
        assert!(!Policy::default().is_active());
    }
}
