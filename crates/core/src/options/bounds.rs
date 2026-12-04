//! The option bounds' own notice and change rules: they move as the other risk parameters do, by a notice of
//! seven days from the operator while rotation is off and by a passed vote while votes govern, never at once.

use crate::engine::Engine;
use crate::operator_bounds::ParamsNotice;
use crate::options::OptionConfig;
use crate::protocol::ProtocolVersion;

impl Engine {
    /// Checks the option bounds a notice names, if any.
    /// Error cases:
    /// - before `V104`
    /// - bounds `OptionConfig::validate` refuses
    pub(crate) fn check_options_notice(&self, options: Option<&OptionConfig>) -> Result<(), String> {
        let Some(options) = options else { return Ok(()) };
        if self.protocol_version < ProtocolVersion::V104 {
            return Err(format!("an option bounds notice needs protocol {:?}", ProtocolVersion::V104));
        }
        options.validate()
    }

    /// From `V104`, checks parameters change the option bounds, or name them where none were named, only to the
    /// bounds a notice names whose time has come. Before `V104` a series cannot list, so they change freely, for
    /// the activation to take up. A `voted` change's notice is its vote's.
    /// Error cases:
    /// - from `V104`, unless `voted`, changed bounds no notice names, or whose notice takes effect later than the
    ///   sequenced time or has lapsed
    pub(crate) fn check_options_change(
        &self,
        options: &Option<OptionConfig>,
        current: &Option<OptionConfig>,
        voted: bool,
    ) -> Result<(), String> {
        if options == current || voted || self.protocol_version < ProtocolVersion::V104 {
            return Ok(());
        }
        let named = options.as_ref();
        match self.operator_bounds.notice.as_ref().filter(|notice| notice.options.as_ref() == named && named.is_some())
        {
            None => Err("an option bounds change needs a notice of at least seven days".into()),
            Some(notice) => self.check_notice_in_force(notice.effective_at, "the option bounds change"),
        }
    }
}

/// Spends a notice's option bounds once the parameters that apply them take effect.
pub(crate) fn spend_options_notice(
    notice: &mut ParamsNotice,
    before: &Option<OptionConfig>,
    applied: &Option<OptionConfig>,
) {
    if applied != before && notice.options.as_ref() == applied.as_ref() {
        notice.options = None;
    }
}
