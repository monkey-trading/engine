//! The accounts a command's fills touched that a unit reads. The continuation commits the accounts noted and those a
//! check walks, each by its tree's root and size (`closeout::filled`), which stay the same size however many accounts
//! the fills touch. The witness gives the part of each tree on the paths to the accounts the lists name, closed over
//! families, and to those a check takes next: the least account noted, where a check would begin, and the last
//! account a check under way took with the one after it. The step proves each part against the root the continuation
//! commits, or for a unit that returns to a restore point the root kept there, and a unit that reads an account a part
//! leaves out ends with no claim (`tracked::Missing::Filled`).
//!
//! A part whose hash is not the root that the continuation commits for its tree is rejected (`WitnessError::Filled`).
//! A step whose engine holds other touched accounts than the continuation commits is rejected too, as an engine
//! decoded after a fill would be (`StepError::Untouched`).

use std::collections::BTreeSet;

use alloy_primitives::B256;
use serde::{Deserialize, Serialize};

use crate::closeout::{Filled, FilledRoot, FilledRoots, FilledSet};
use crate::engine::Engine;
use crate::machine::work::Task;
use crate::machine::{CommandInput, Continuation, Horizon};
use crate::types::AccountId;
use crate::witness::{Part, WitnessError};

/// The parts of the touched accounts' trees a unit reads, as `Part::encode` writes them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct GivenFilled {
    #[serde(default, skip_serializing_if = "Option::is_none", with = "encoded")]
    noted: Option<Part>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "encoded")]
    checking: Option<Part>,
}

impl GivenFilled {
    /// The parts the unit `continuation` runs next reads, from a whole engine that holds every account a fill touched,
    /// for the lists' `accounts`: none while both sets are empty, or for an engine that holds no tree of them.
    pub(crate) fn new(engine: &Engine, continuation: &Continuation, accounts: &BTreeSet<AccountId>) -> Option<Self> {
        let filled = &engine.filled_accounts;
        let listed = || accounts.iter().copied();
        let after = continuation.program.work.tasks.iter().find_map(|task| match task {
            Task::FilledCheck(check) => check.after,
            _ => None,
        });
        let part = |set: &FilledSet, after: Option<AccountId>| {
            let next = set.next_after(after);
            set.part(listed().chain(after).chain(next)).filter(|_| !set.is_empty())
        };
        let given = GivenFilled { noted: part(&filled.noted, None), checking: part(&filled.checking, after) };
        (given.noted.is_some() || given.checking.is_some()).then_some(given)
    }

    /// The accounts a fill touched that a step's engine holds: the parts given, each proven against the root the
    /// continuation commits for its set, or for a unit that returns to a restore point the one kept there, at which no
    /// check is under way. A set no part is given for holds none of its accounts but where it is empty.
    /// Error cases:
    /// - a part whose root is not its set's
    pub(crate) fn proven(
        given: Option<&Self>,
        continuation: &Continuation,
        horizon: Horizon,
        here: B256,
        input: &CommandInput,
    ) -> Result<Filled, WitnessError> {
        let roots = match continuation.next_return_point(horizon, here, input) {
            Some(point) => FilledRoots { noted: point.filled_accounts, checking: FilledRoot::default() },
            None => continuation.filled_accounts,
        };
        let set = |part: Option<&Part>, root: FilledRoot| match part {
            Some(part) if part.hash() != root.root => Err(WitnessError::Filled),
            Some(part) => Ok(FilledSet::given(Some(part.clone()), root)),
            None => Ok(FilledSet::given(root.is_empty().then_some(Part::Empty), root)),
        };
        let noted = set(given.and_then(|given| given.noted.as_ref()), roots.noted)?;
        let checking = set(given.and_then(|given| given.checking.as_ref()), roots.checking)?;
        Ok(Filled::given(noted, checking))
    }
}

/// A part as the hex of its encoding (`Part::encode`).
mod encoded {
    use alloy_primitives::Bytes;
    use serde::de::Error;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use crate::witness::Part;

    pub(super) fn serialize<S: Serializer>(part: &Option<Part>, serializer: S) -> Result<S::Ok, S::Error> {
        let bytes = part.as_ref().map(|part| {
            let mut out = Vec::new();
            part.encode(&mut out);
            Bytes::from(out)
        });
        bytes.serialize(serializer)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Part>, D::Error> {
        let Some(bytes) = Option::<Bytes>::deserialize(deserializer)? else { return Ok(None) };
        let mut at = 0;
        let part = Part::decode(&bytes, &mut at).filter(|_| at == bytes.len());
        part.map(Some).ok_or_else(|| D::Error::custom("bytes that encode no part"))
    }
}
