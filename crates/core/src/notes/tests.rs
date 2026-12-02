use super::*;
use crate::notes::terms::worse_for_holders;

#[test]
fn terms_inside_the_versions_bounds_pass_and_each_bound_refuses_one_step_past_it() {
    assert_eq!(check_note_terms(&launch()), Ok(()));
    let edges = NoteTerms {
        coupon_bps: *COUPON_BPS.end(),
        tier_boosts_bps: vec![*BOOST_BPS.end(); MAX_BOOSTS],
        coverage_bps: *COVERAGE_BPS.end(),
        redemption_notice_ms: *REDEMPTION_NOTICE_MS.end(),
        cut_notice_ms: MAX_CUT_NOTICE_MS,
    };
    assert_eq!(check_note_terms(&edges), Ok(()));
    let closed = NoteTerms { coupon_bps: 0, tier_boosts_bps: Vec::new(), coverage_bps: 0, ..launch() };
    assert_eq!(check_note_terms(&closed), Ok(()));
    let refused: [(&str, NoteTerms); 9] = [
        ("coupon", NoteTerms { coupon_bps: COUPON_BPS.end() + 1, ..launch() }),
        ("coupon", NoteTerms { coupon_bps: -1, ..launch() }),
        ("tier boosts", NoteTerms { tier_boosts_bps: vec![0; MAX_BOOSTS + 1], ..launch() }),
        ("tier boosts", NoteTerms { tier_boosts_bps: vec![0, BOOST_BPS.end() + 1], ..launch() }),
        ("tier boosts", NoteTerms { tier_boosts_bps: vec![500, 400], ..launch() }),
        ("coverage", NoteTerms { coverage_bps: COVERAGE_BPS.end() + 1, ..launch() }),
        ("redemption notice", NoteTerms { redemption_notice_ms: REDEMPTION_NOTICE_MS.start() - 1, ..launch() }),
        ("cut notice", NoteTerms { cut_notice_ms: launch().redemption_notice_ms, ..launch() }),
        ("cut notice", NoteTerms { cut_notice_ms: MAX_CUT_NOTICE_MS + 1, ..launch() }),
    ];
    for (named, terms) in refused {
        let reason = check_note_terms(&terms).expect_err(named);
        assert!(reason.contains(named), "{named}: {reason}");
    }
}

#[test]
fn a_change_is_worse_for_holders_exactly_when_one_term_moves_against_them() {
    let base = launch();
    let worse = [
        NoteTerms { coupon_bps: base.coupon_bps - 1, ..launch() },
        NoteTerms { tier_boosts_bps: vec![0, 1_000, 2_000, 2_999], ..launch() },
        // A shorter table drops the last tiers to its own last boost.
        NoteTerms { tier_boosts_bps: vec![0, 1_000], ..launch() },
        NoteTerms { coverage_bps: base.coverage_bps + 1, ..launch() },
        NoteTerms { redemption_notice_ms: base.redemption_notice_ms + 1, ..launch() },
        NoteTerms { cut_notice_ms: base.cut_notice_ms - 1, ..launch() },
    ];
    for terms in &worse {
        assert!(worse_for_holders(&base, terms), "{terms:?}");
    }
    let better = [
        launch(),
        NoteTerms { coupon_bps: base.coupon_bps + 1, ..launch() },
        NoteTerms { tier_boosts_bps: vec![0, 1_000, 2_000, 3_000, 3_000], ..launch() },
        NoteTerms { coverage_bps: base.coverage_bps - 1, ..launch() },
        NoteTerms { redemption_notice_ms: base.redemption_notice_ms - 1, ..launch() },
        NoteTerms { cut_notice_ms: base.cut_notice_ms + 1, ..launch() },
    ];
    for terms in &better {
        assert!(!worse_for_holders(&base, terms), "{terms:?}");
    }
}

#[test]
fn a_tier_past_the_boost_table_takes_its_last_entry_and_an_empty_table_adds_nothing() {
    let terms = launch();
    assert_eq!(
        (0..6).map(|tier| terms.boost_bps(tier)).collect::<Vec<_>>(),
        vec![0, 1_000, 2_000, 3_000, 3_000, 3_000]
    );
    let none = NoteTerms { tier_boosts_bps: Vec::new(), ..launch() };
    assert_eq!(none.boost_bps(3), 0);
}

#[test]
fn a_holding_is_worth_its_claim_at_a_notes_value_rounded_down_as_the_exit_values_a_position() {
    // `(mark - 0) * qty / 1e9`, floored, as `ExitVerifier._usdPnl` computes it.
    let claim = Fixed::from_raw(1_000_000_000_007);
    let value = Fixed::from_raw(333_333_333);
    assert_eq!(worth(claim, value).raw(), (claim.raw() * value.raw()) / 1_000_000_000);
    assert_eq!(worth(claim, Fixed::ONE), claim);
    assert_eq!(worth(claim, Fixed::ZERO), Fixed::ZERO);
}

// ── Helpers ──

/// Terms within every bound: a 5% coupon, boosts up to 30%, k = 3, a 28-day notice and a 35-day cut notice.
fn launch() -> NoteTerms {
    NoteTerms {
        coupon_bps: 500,
        tier_boosts_bps: vec![0, 1_000, 2_000, 3_000],
        coverage_bps: 30_000,
        redemption_notice_ms: 28 * DAY_MS,
        cut_notice_ms: 35 * DAY_MS,
    }
}
