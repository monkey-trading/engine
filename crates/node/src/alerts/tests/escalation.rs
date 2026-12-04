//! A Warning that becomes Critical, routed to two receivers: each route sees one start and one end.

use super::*;

/// The `status` and `severity` of the pages a receiver took, in order.
fn pages(receiver: &Receiver) -> Vec<(String, String)> {
    let text = |body: &Value, field: &str| body[field].as_str().unwrap_or_default().to_owned();
    receiver.bodies().iter().map(|body| (text(body, "status"), text(body, "severity"))).collect()
}

fn pair(status: &str, severity: &str) -> (String, String) {
    (status.to_owned(), severity.to_owned())
}

#[tokio::test]
async fn an_escalation_ends_the_warning_routes_episode_and_leaves_the_critical_one_open_until_its_resolve() {
    let (critical, warning_route) = (Receiver::start(vec![]).await, Receiver::start(vec![]).await);
    let cfg = outbox_config();
    let make = || routes(Some(&critical.url("/c")), Some(&warning_route.url("/w")));
    // First run: the alert pages as a Warning, then escalates, and the node stops with the episode open.
    let (layer, router) = channel(make(), Arc::new(Metrics::new()));
    let routing = router.spawn(Duration::from_secs(3600), &cfg).await.unwrap();
    layer.lines.send(warning("fork", 1)).await.unwrap();
    layer.lines.send(alert("fork", 1)).await.unwrap();
    routing.drain(Duration::from_secs(10)).await;
    assert_eq!(pages(&warning_route), [pair("firing", "warning"), pair("resolved", "warning")]);
    assert_eq!(pages(&critical), [pair("firing", "critical")]);
    let ended = &warning_route.bodies()[1];
    assert!(ended["summary"].as_str().unwrap().to_lowercase().contains("critical"), "{ended}");
    // Second run: the outbox holds the episode at Critical, so its resolve ends it on the Critical route alone.
    let (layer, router) = channel(make(), Arc::new(Metrics::new()));
    let routing = router.spawn(Duration::from_secs(3600), &cfg).await.unwrap();
    layer.lines.send(resolve("fork", 1)).await.unwrap();
    routing.drain(Duration::from_secs(10)).await;
    assert_eq!(pages(&critical), [pair("firing", "critical"), pair("resolved", "critical")]);
    assert_eq!(warning_route.bodies().len(), 2, "the Warning route's episode ended once, at the escalation");
}

#[tokio::test]
async fn with_no_warning_route_an_escalation_stores_no_warning_page_and_the_critical_episode_still_resolves() {
    let critical = Receiver::start(vec![]).await;
    let (layer, router) = channel(routes(Some(&critical.url("/c")), None), Arc::new(Metrics::new()));
    let routing = router.spawn(Duration::from_secs(3600), &outbox_config()).await.unwrap();
    layer.lines.send(warning("fork", 1)).await.unwrap();
    layer.lines.send(alert("fork", 1)).await.unwrap();
    layer.lines.send(resolve("fork", 1)).await.unwrap();
    routing.drain(Duration::from_secs(10)).await;
    assert_eq!(pages(&critical), [pair("firing", "critical"), pair("resolved", "critical")]);
}
