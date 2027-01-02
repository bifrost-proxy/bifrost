//! The embedding CLI supplies the same pure typed parser used at its own
//! entry point. Registration does not grant permission to run anything.
use bifrost_command::operation::Operation;
use std::sync::OnceLock;

type Classifier = fn(&[String]) -> Option<Operation>;
static CLASSIFIER: OnceLock<Classifier> = OnceLock::new();

pub fn register(classify: Classifier) {
    let _ = CLASSIFIER.set(classify);
}

/// Only accepts a single explicit argv. No shell text, stdin, MCP sessions
/// or classification based on user-supplied risk labels.
pub fn classify(args: &[String]) -> Option<Operation> {
    if args.is_empty()
        || args.len() > 96
        || args
            .iter()
            .any(|a| a.len() > 4096 || a.chars().any(char::is_control))
    {
        return None;
    }
    CLASSIFIER.get()?(args).filter(|op| !matches!(op, Operation::Unknown | Operation::Mcp))
}

#[cfg(test)]
mod tests {
    #[test]
    fn rejects_unframed_commands() {
        assert!(super::classify(&[]).is_none());
        assert!(super::classify(&["traffic\nclear".into()]).is_none());
        assert!(super::classify(&vec!["x".into(); 97]).is_none());
    }
}
