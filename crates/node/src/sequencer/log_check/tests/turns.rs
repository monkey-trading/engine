//! The node's mirrors of the schedule and the registry that move the turns: the next turn's assignment, rotation
//! turned off, and an installation that ends the turns.

use super::*;

impl Node {
    /// Mirrors the turn after this node's for the other member, and moves past its boundary, where the
    /// other member's key applies on this node before any handover.
    pub(super) fn hand_over_turn(&mut self) {
        let (next, other) = (self.turn + 1, other());
        let (candidate, admin_key) = (other.candidate, other.admin_key);
        let (reason, block, chain_ref) = (TurnReason::Draw, 15, "0x05:0".to_owned());
        let assignment = RegistryTurn {
            turn: next,
            set: 1,
            position: 0,
            reason,
            candidate,
            admin_key,
            block,
            chain_ref,
            release: None,
            generation: None,
            input: None,
        };
        let events = self.seq.sequence(Command::AssignTurn(assignment)).unwrap().expect("admitted");
        assert!(matches!(events.last(), Some(Event::TurnAssigned { .. })), "{events:?}");
        let begins = engine_core::turns::boundary(next).unwrap();
        self.clock.advance(Duration::from_millis((begins + 1_000 - self.clock.now_ms()) as u64));
        self.seq.trust(sample_around(self.clock.as_ref())).unwrap();
        self.seq.sequence(Command::Tick).unwrap().expect("admitted");
        assert_eq!(self.seq.engine.daily_turns().in_effect.map(|turn| turn.turn), Some(next));
    }

    /// Mirrors the timelock turning rotation off, which leaves the drawn turns standing.
    pub(super) fn turn_rotation_off(&mut self) {
        let off = Command::SwitchRotation {
            enabled: false,
            election_cancelled: false,
            block: 14,
            chain_ref: "0x04:0".into(),
            input: None,
        };
        let events = self.seq.sequence(off).unwrap().expect("admitted");
        assert!(!events.iter().any(|event| matches!(event, Event::ElectionRejected { .. })), "{events:?}");
    }

    /// Turns rotation off, if it is on, and mirrors the timelock's installation of an operator, which ends the turns.
    pub(super) fn end_turns(&mut self) {
        if self.seq.engine.operator_election().rotation_enabled {
            self.turn_rotation_off();
        }
        let (candidate, admin_key) = (AccountId([0xc9; 20]), AccountId([0xd9; 20]));
        let installation = RegistryInstallation {
            candidate,
            admin_key,
            admin_pq_key_id: None,
            block: 16,
            chain_ref: "0x06:0".into(),
            release: None,
            input: None,
        };
        let events = self.seq.sequence(Command::InstallOperator(installation)).unwrap().expect("admitted");
        assert!(events.iter().any(|event| matches!(event, Event::OperatorInstalled { .. })), "{events:?}");
        assert!(self.seq.engine.daily_turns().in_effect.is_none(), "the installation left a turn in effect");
    }
}
