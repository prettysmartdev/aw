//! The shapes of `aw:hooks@0.1.0` that differ from the current contract, for
//! hooks built against it (`wit.md` rule 2).
//!
//! Only `tool-activity` differs among the types: it has no `progress` case
//! in `0.1.0`, so an `event` cannot be passed to or taken from a `0.1.0`
//! component as the current type. The types here mirror
//! `wit/released/v0.1.0/aw-hooks/types.wit`; everything inside them is
//! unchanged and reuses the current bindings.
//!
//! The other difference, the result of `tools.call`, is a function type and
//! is adapted where the call is made (see [`tools`](super::tools)).

use wasmtime::component::{ComponentType, Lift, Lower};

use crate::bindings::types::{Custom, Event, HookError, ToolActivity, ToolCall, ToolRefusal, ToolRun};

/// `tool-activity` of `aw:hooks@0.1.0`.
#[derive(Debug, Clone, PartialEq, ComponentType, Lift, Lower)]
#[component(variant)]
pub(super) enum ToolActivityV01 {
    #[component(name = "started")]
    Started(ToolCall),
    #[component(name = "finished")]
    Finished(ToolRun),
    #[component(name = "refused")]
    Refused(ToolRefusal),
}

/// `event` of `aw:hooks@0.1.0`.
#[derive(Debug, Clone, PartialEq, ComponentType, Lift, Lower)]
#[component(variant)]
pub(super) enum EventV01 {
    #[component(name = "session-start")]
    SessionStart,
    #[component(name = "session-end")]
    SessionEnd,
    #[component(name = "turn-start")]
    TurnStart,
    #[component(name = "turn-end")]
    TurnEnd,
    #[component(name = "tool")]
    Tool(ToolActivityV01),
    #[component(name = "error")]
    Error(HookError),
    #[component(name = "custom")]
    Custom(Custom),
}

impl EventV01 {
    /// `event` as a `0.1.0` hook takes it, or `None` for one its types
    /// cannot say: a tool call's progress. Nothing of such an event is
    /// passed on in another shape.
    pub(super) fn of(event: Event) -> Option<Self> {
        Some(match event {
            Event::SessionStart => Self::SessionStart,
            Event::SessionEnd => Self::SessionEnd,
            Event::TurnStart => Self::TurnStart,
            Event::TurnEnd => Self::TurnEnd,
            Event::Tool(ToolActivity::Started(call)) => Self::Tool(ToolActivityV01::Started(call)),
            Event::Tool(ToolActivity::Finished(run)) => Self::Tool(ToolActivityV01::Finished(run)),
            Event::Tool(ToolActivity::Refused(refusal)) => Self::Tool(ToolActivityV01::Refused(refusal)),
            Event::Tool(ToolActivity::Progress(_)) => return None,
            Event::Error(error) => Self::Error(error),
            Event::Custom(custom) => Self::Custom(custom),
        })
    }
}

impl From<EventV01> for Event {
    fn from(event: EventV01) -> Self {
        match event {
            EventV01::SessionStart => Self::SessionStart,
            EventV01::SessionEnd => Self::SessionEnd,
            EventV01::TurnStart => Self::TurnStart,
            EventV01::TurnEnd => Self::TurnEnd,
            EventV01::Tool(ToolActivityV01::Started(call)) => Self::Tool(ToolActivity::Started(call)),
            EventV01::Tool(ToolActivityV01::Finished(run)) => Self::Tool(ToolActivity::Finished(run)),
            EventV01::Tool(ToolActivityV01::Refused(refusal)) => Self::Tool(ToolActivity::Refused(refusal)),
            EventV01::Error(error) => Self::Error(error),
            EventV01::Custom(custom) => Self::Custom(custom),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bindings::types::{ToolProgress, ToolUpdate};

    fn call() -> ToolCall {
        ToolCall {
            id: "1".to_string(),
            name: "shell".to_string(),
            arguments: "{}".to_string(),
        }
    }

    #[test]
    fn progress_has_no_shape_in_the_released_contract() {
        let progress = Event::Tool(ToolActivity::Progress(ToolUpdate {
            call_id: "1".to_string(),
            progress: ToolProgress {
                output: Vec::new(),
                status: Some("secret".to_string()),
                done: None,
                deadline: None,
                ext: Vec::new(),
            },
        }));
        assert_eq!(EventV01::of(progress), None);
    }

    #[test]
    fn every_other_event_crosses_unchanged_both_ways() {
        let refusal = ToolRefusal {
            call: call(),
            reason: "no".to_string(),
        };
        for event in [
            Event::SessionStart,
            Event::SessionEnd,
            Event::TurnStart,
            Event::TurnEnd,
            Event::Tool(ToolActivity::Started(call())),
            Event::Tool(ToolActivity::Refused(refusal)),
            Event::Error(HookError::Denied("no".to_string())),
        ] {
            let adapted = EventV01::of(event.clone()).unwrap_or_else(|| panic!("{event:?} has a 0.1.0 shape"));
            assert_eq!(Event::from(adapted), event);
        }
    }
}
