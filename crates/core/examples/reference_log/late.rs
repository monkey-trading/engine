//! The newest versions' parts of the reference session, in order.

use crate::common::Harness;
use crate::{
    v87, v88, v89, v90, v91, v92, v93, v94, v95, v96, v97, v98, v99, v100, v101, v102, v103, v104, v105, v106, v107,
    v108, v109, v110, v111, v112, v113, v114, v115, v116, v117, v118, v119, v120, v121, v122, v123, v124, v125, v126,
    v127, v128,
};

/// Runs the parts of `V87` to `V128` over `h`.
pub(crate) fn sessions(h: &mut Harness) {
    for session in [v87::session, v88::session, v89::session, v90::session, v91::session, v92::session, v93::session] {
        session(h);
    }
    for session in [v94::session, v95::session, v96::session, v97::session, v98::session, v99::session, v100::session] {
        session(h);
    }
    v101::session(h);
    v102::session(h);
    v103::session(h);
    v104::session(h);
    v105::session(h);
    v106::session(h);
    v107::session(h);
    v108::session(h);
    v109::session(h);
    v110::session(h);
    v111::session(h);
    v112::session(h);
    v113::session(h);
    v114::session(h);
    v115::session(h);
    v116::session(h);
    v117::session(h);
    v118::session(h);
    v119::session(h);
    v120::session(h);
    v121::session(h);
    v122::session(h);
    v123::session(h);
    v124::session(h);
    v125::session(h);
    v126::session(h);
    v127::session(h);
    v128::session(h);
}
