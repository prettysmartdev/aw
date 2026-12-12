use std::fmt;
use std::str::FromStr;

/// The kind of a hook: which step of the agent loop it implements.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HookKind {
    /// The loop itself. Exactly one per session.
    Driver,
    /// Produces user turns.
    Input,
    /// Builds the model request.
    Context,
    /// A model backend.
    Model,
    /// Lists and runs tools.
    Tools,
    /// Decides whether tool calls may run.
    Gate,
    /// Asks the user questions.
    Prompt,
    /// Shows the session to the user.
    Output,
}

impl HookKind {
    /// Every kind, in loop order.
    pub const ALL: [HookKind; 8] = [
        HookKind::Driver,
        HookKind::Input,
        HookKind::Context,
        HookKind::Model,
        HookKind::Tools,
        HookKind::Gate,
        HookKind::Prompt,
        HookKind::Output,
    ];

    /// Every kind's name, in loop order.
    pub const NAMES: [&'static str; 8] = {
        let mut names = [""; 8];
        let mut i = 0;
        while i < names.len() {
            names[i] = HookKind::ALL[i].as_str();
            i += 1;
        }
        names
    };

    /// The kind's name as written in manifests and WIT.
    pub const fn as_str(self) -> &'static str {
        match self {
            HookKind::Driver => "driver",
            HookKind::Input => "input",
            HookKind::Context => "context",
            HookKind::Model => "model",
            HookKind::Tools => "tools",
            HookKind::Gate => "gate",
            HookKind::Prompt => "prompt",
            HookKind::Output => "output",
        }
    }
}

impl fmt::Display for HookKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A string that names no hook kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownKind;

impl FromStr for HookKind {
    type Err = UnknownKind;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        HookKind::ALL
            .into_iter()
            .find(|kind| kind.as_str() == s)
            .ok_or(UnknownKind)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_round_trip_through_their_names() {
        for kind in HookKind::ALL {
            assert_eq!(kind.as_str().parse(), Ok(kind));
        }
        assert_eq!("modle".parse::<HookKind>(), Err(UnknownKind));
    }
}
