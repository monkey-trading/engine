//! The walks a micro-step takes one member a unit beyond the emission close (`Engine::step`), each replayed whole and
//! unit by unit to the same events, roots and entry digests: the senior notes' accrual at an epoch's end, at a waiting
//! change of terms and at an immediate one (`resumable_walks/notes.rs`); the staking epoch close's walk of the accounts
//! for their reserves, the stakes' sum and the stakers' credits, and the awards' approval and payment
//! (`resumable_walks/closes.rs`); and a continuation naming a walk no unit can go on from refused before it changes
//! anything (`resumable_walks/malformed.rs`). The binary settlement's walks are in `binaries/micro_steps.rs`, beside the
//! books they settle.

mod common;

#[path = "resumable_walks/closes.rs"]
mod closes;
#[path = "resumable_walks/malformed.rs"]
mod malformed;
#[path = "resumable_walks/notes.rs"]
mod notes;
