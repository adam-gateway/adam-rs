//! When a run summarises its history: the three words a folder, a message and an embedding host
//! choose among (ADR 0119). The words are relative to the budget the model leaves, never a number of
//! tokens, so one choice holds for every model.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// How soon a history that grows is summarised. A closed list on purpose: a new variant must fail to
/// compile where a point is matched.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CompactionPoint {
    /// At half the history of [`Normal`](Self::Normal): cheaper calls, and the exact words go sooner.
    Early,
    /// At the agent's own history budget.
    #[default]
    Normal,
    /// At twice the agent's history limit, as far as the model's known window leaves room.
    Late,
}

impl CompactionPoint {
    /// The three points, soonest first.
    pub const ALL: [Self; 3] = [Self::Early, Self::Normal, Self::Late];

    /// The word on the wire and in a folder: `early`, `normal` or `late`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Early => "early",
            Self::Normal => "normal",
            Self::Late => "late",
        }
    }
}

impl fmt::Display for CompactionPoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A word that is none of the three points.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotACompactionPoint(pub String);

impl fmt::Display for NotACompactionPoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:?} is not when a history is summarised: use early, normal or late",
            self.0
        )
    }
}

impl std::error::Error for NotACompactionPoint {}

impl FromStr for CompactionPoint {
    type Err = NotACompactionPoint;

    fn from_str(word: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|point| point.as_str() == word)
            .ok_or_else(|| NotACompactionPoint(word.to_owned()))
    }
}

/// The word of a message that goes back to the agent's own point.
const DEFAULT_WORD: &str = "default";

/// What a message says about the point: one of the three, or back to the agent's own. A message that
/// says nothing leaves the conversation as it is, so going back needs a word.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompactionAsk {
    /// `default`: the agent's own point, whatever an earlier message named.
    AgentDefault,
    /// The point from this message on.
    At(CompactionPoint),
}

impl CompactionAsk {
    /// The word on the wire: `default`, or the point's.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AgentDefault => DEFAULT_WORD,
            Self::At(point) => point.as_str(),
        }
    }

    /// The point it names, `None` for the agent's own.
    pub const fn point(self) -> Option<CompactionPoint> {
        match self {
            Self::AgentDefault => None,
            Self::At(point) => Some(point),
        }
    }
}

impl From<Option<CompactionPoint>> for CompactionAsk {
    fn from(point: Option<CompactionPoint>) -> Self {
        point.map_or(Self::AgentDefault, Self::At)
    }
}

impl FromStr for CompactionAsk {
    type Err = NotACompactionPoint;

    fn from_str(word: &str) -> Result<Self, Self::Err> {
        if word == DEFAULT_WORD {
            return Ok(Self::AgentDefault);
        }
        word.parse().map(Self::At)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_word_reads_back_and_no_other_does() {
        for point in CompactionPoint::ALL {
            assert_eq!(point.as_str().parse(), Ok(point));
            assert_eq!(point.as_str().parse(), Ok(CompactionAsk::At(point)));
            assert_eq!(
                serde_json::to_value(point).ok(),
                Some(serde_json::json!(point.as_str()))
            );
        }
        assert_eq!("default".parse(), Ok(CompactionAsk::AgentDefault));
        for word in ["", "Early", "later", "default"] {
            assert!(word.parse::<CompactionPoint>().is_err(), "{word}");
        }
        assert_eq!(CompactionPoint::default(), CompactionPoint::Normal);
        assert_eq!(CompactionAsk::from(None), CompactionAsk::AgentDefault);
    }
}
