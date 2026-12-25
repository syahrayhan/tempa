//! The change tour: the agent walks the reader through a branch's changes in
//! the order they are easiest to understand, like a guided PR review.

/// The prompt for a tour of the work directory's changes. `focus` narrows it,
/// for example to a folder or a concern.
pub fn tour_prompt(focus: &str) -> String {
    let focus = focus.trim();
    let scope = if focus.is_empty() {
        String::new()
    } else {
        format!("\nFocus on: {focus}\n")
    };
    format!(
        "Give me a guided tour of the changes on this branch, as a reviewer would want to read them.\n{scope}\n\
         Find the changes yourself: committed work since the branch left the default branch \
         (use the merge base with origin's default branch), plus uncommitted and untracked files. \
         Do not change any file.\n\n\
         Then write the tour:\n\
         1. One paragraph on what the change does and why.\n\
         2. The stops, in reading order (start with the types or data the rest builds on, end with \
         wiring and tests). For each stop give the file and line range, what changed, and why it \
         matters. Group small related edits into one stop.\n\
         3. Risks: behaviour changes, edge cases, migrations, anything that could break, and which \
         tests cover it or are missing.\n\
         4. What I should try by hand to check it works.\n\
         Keep each stop short and quote only the lines that need it."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tour_prompt_mentions_focus_only_when_given() {
        assert!(!tour_prompt("").contains("Focus on"));
        assert!(tour_prompt(" the store ").contains("Focus on: the store"));
        assert!(tour_prompt("").contains("Do not change any file"));
    }
}
