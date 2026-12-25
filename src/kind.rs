//! The reviews that can run on a pull request. Each is one agent run with its own prompt. To add
//! one, write its prompt in src/prompts and list it in `KINDS`.

#[derive(Debug, PartialEq, Eq)]
pub struct ReviewKind {
    /// How the `reviews` input names it.
    pub name: &'static str,
    pub title: &'static str,
    /// What to look for, how to rate it and what to say in the summary.
    prompt: &'static str,
}

/// The review that runs when the `reviews` input is not set.
pub const GENERAL: ReviewKind =
    ReviewKind { name: "general", title: "General", prompt: include_str!("prompts/general.md") };

/// Every review, in the order results are shown.
pub static KINDS: [ReviewKind; 4] = [
    GENERAL,
    ReviewKind { name: "architecture", title: "Architecture", prompt: include_str!("prompts/architecture.md") },
    ReviewKind { name: "security", title: "Security", prompt: include_str!("prompts/security.md") },
    ReviewKind { name: "slop", title: "Slop", prompt: include_str!("prompts/slop.md") },
];

impl ReviewKind {
    /// `others` are the titles of the reviews running alongside this one.
    pub fn system_prompt(&self, others: &[&str], instructions: Option<&str>) -> String {
        let mut prompt = include_str!("prompts/system.md").trim_end().replace("{{review}}", self.prompt.trim_end());
        if !others.is_empty() {
            prompt.push_str(&format!(
                "\n\nSeparate reviewers cover these aspects of the same pull request: {}. Leave those to them, so that no problem is reported twice.",
                others.join(", ")
            ));
        }
        if let Some(instructions) = instructions {
            prompt.push_str(&format!("\n\nAdditional review instructions from the repository owner:\n{instructions}"));
        }
        prompt
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_prompt_combines_the_review_the_other_reviewers_and_the_instructions() {
        for kind in &KINDS {
            let prompt = kind.system_prompt(&[], None);
            assert!(prompt.contains(kind.prompt.trim_end()) && !prompt.contains("{{"), "{}", kind.name);
            assert!(!prompt.contains("Separate reviewers"));
        }
        let prompt = GENERAL.system_prompt(&["Security", "Slop"], Some("We use tabs."));
        assert!(prompt.contains("the same pull request: Security, Slop."));
        assert!(prompt.ends_with("We use tabs."));
    }
}
