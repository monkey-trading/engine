//! The custody quorum's three proxies on the scenarios' chain.

use std::process::{Command as Process, Stdio};
use std::time::Duration;

use tokio::time::sleep;

use crate::checkpoints::scenario::Anvil;

impl super::Chain {
    /// Pauses the custody quorum's three proxies, so a node's custody watcher reads nothing until they `resume`, or
    /// resumes them; the scenario's own reads and the checkpoint worker's posts go to Anvil directly.
    pub(in crate::custody::tests::election_scenario) fn hold_custody_reads(&self, held: bool) {
        let signal = if held { "-STOP" } else { "-CONT" };
        for proxy in &self._proxies {
            let status = Process::new("kill").args([signal, &proxy.0.id().to_string()]).status().expect("kill runs");
            assert!(status.success(), "signalling the proxy {} with {signal}", proxy.0.id());
        }
    }
}

/// Three local proxies to the same Anvil, for the custody quorum; production uses independent
/// operators.
pub(in crate::custody::tests::election_scenario) async fn proxies(target: &str) -> (Vec<Anvil>, Vec<String>) {
    let mut children = Vec::new();
    let mut urls = Vec::new();
    for _ in 0..3 {
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        children.push(Anvil(
            Process::new("python3")
                .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/../../scripts/dev-rpc-proxy.py"))
                .args(["--port", &port.to_string(), "--target", target])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("Python3 installed"),
        ));
        crate::test_support::wait_for("the RPC proxy to accept connections", async {
            while tokio::net::TcpStream::connect(("127.0.0.1", port)).await.is_err() {
                sleep(Duration::from_millis(30)).await;
            }
        })
        .await;
        urls.push(format!("http://127.0.0.1:{port}"));
    }
    (children, urls)
}
