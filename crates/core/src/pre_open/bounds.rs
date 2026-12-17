//! The pre-open windows' notice and change rules: they move by a notice of seven days from the operator while
//! rotation is off and by a passed vote while votes govern, never at once, as the other risk parameters do.

use crate::engine::Engine;
use crate::operator_bounds::ParamsNotice;
use crate::params::ProtocolParams;
use crate::pre_open::PreOpenWindows;
use crate::protocol::ProtocolVersion;

impl Engine {
    /// Checks a notice's pre-open windows.
    /// Error cases:
    /// - windows before `V112`, or windows `PreOpenWindows::validate` refuses
    pub(crate) fn check_pre_open_notice(&self, windows: Option<&PreOpenWindows>) -> Result<(), String> {
        let Some(windows) = windows else { return Ok(()) };
        if self.protocol_version < ProtocolVersion::V112 {
            return Err(format!("a pre-open window notice needs protocol {:?}", ProtocolVersion::V112));
        }
        windows.validate()
    }

    /// Checks a change of the pre-open windows from `current` to `windows`, from `V112`: unless `voted`, a notice
    /// in force names them.
    /// Error cases:
    /// - from `V112`, unless `voted`, a change no notice names, or whose notice takes effect later than the
    ///   sequenced time or has lapsed
    pub(crate) fn check_pre_open_change(
        &self,
        windows: &Option<PreOpenWindows>,
        current: &Option<PreOpenWindows>,
        voted: bool,
    ) -> Result<(), String> {
        if windows == current || voted || self.protocol_version < ProtocolVersion::V112 {
            return Ok(());
        }
        let named = windows.as_ref();
        match self.operator_bounds.notice.as_ref().filter(|n| n.pre_open.as_ref() == named && named.is_some()) {
            None => Err("a pre-open window change needs a notice of at least seven days".into()),
            Some(notice) => self.check_notice_in_force(notice.effective_at, "the pre-open window change"),
        }
    }
}

/// Spends a notice's pre-open windows once the parameters that apply them take effect.
pub(crate) fn spend_pre_open_notice(notice: &mut ParamsNotice, before: &ProtocolParams, applied: &ProtocolParams) {
    if applied.pre_open != before.pre_open && notice.pre_open == applied.pre_open {
        notice.pre_open = None;
    }
}
