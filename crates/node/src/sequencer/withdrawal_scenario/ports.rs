//! The loopback ports the scenarios name before their nodes bind them.

/// Names an unused loopback TCP port for a subsequently spawned process, below the range the system hands out
/// as the source ports of outgoing connections: a port from `127.0.0.1:0` can be taken by one of the scenario's
/// own connections (a chain's RPC client, a stream) before the node binds it, and the scenarios restart nodes
/// on the ports they named at the start (`crate::test_support::quiet_addr`).
/// Error cases:
/// - none; the signature keeps the fallible form its callers use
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
