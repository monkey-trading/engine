//! The loopback ports the scenarios name before their nodes bind them.

/// Names a loopback port below the source-port range, never twice in this process (`crate::test_support::quiet_addr`).
/// # Panics
/// - every port of `quiet_addr`'s range is in use
pub(super) fn free_port() -> anyhow::Result<u16> {
    Ok(crate::test_support::quiet_addr().port())
}

#[cfg(test)]
mod tests {
    use super::free_port;

    #[test]
    fn the_scenarios_ports_lie_below_the_source_port_range_and_never_repeat() {
        let ports: Vec<u16> = (0..40).map(|_| free_port().unwrap()).collect();
        assert!(ports.iter().all(|port| *port < 32_768), "{ports:?}");
        let distinct: std::collections::BTreeSet<_> = ports.iter().collect();
        assert_eq!(distinct.len(), ports.len(), "{ports:?}");
    }
}
