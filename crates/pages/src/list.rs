//! The one form of a list in an answer.

use schemars::JsonSchema;
use serde::Serialize;

use crate::say;

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct List<T> {
    /// Of the whole list; `null` where nothing counts it.
    pub total: Option<u64>,
    /// `total` can be too high by some events that are stored twice for a while; left out where it is exact.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub approximate: bool,
    /// The number of the first row that stands here, from 1.
    pub first: u64,
    /// The rows that stand here.
    pub rows: Vec<T>,
    /// What to ask for as `after` to get the rows behind these; `null` at the end.
    pub next: Option<String>,
}

/// How many there are: of a whole list, whatever part of it stands on a page.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Total {
    /// `None` where nothing counts them.
    pub n: Option<u64>,
    /// It can be too high.
    pub is_about: bool,
}

impl Total {
    /// `214`, `about 24,000,000`
    pub(crate) fn words(self) -> Option<String> {
        let say = if self.is_about {
            say::about
        } else {
            say::count
        };
        self.n.map(say)
    }
}

impl<T: Into<Option<u64>>> From<T> for Total {
    fn from(n: T) -> Total {
        Total {
            n: n.into(),
            is_about: false,
        }
    }
}

impl<T> List<T> {
    pub(crate) fn of(&self) -> Total {
        Total {
            n: self.total,
            is_about: self.approximate,
        }
    }
}
