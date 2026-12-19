//! Quick read-only probe against the running tailscaled:
//! `cargo run -p ts-localapi --example probe`
use ts_localapi::Client;

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let c = Client::new();
    match c.status().await {
        Ok(st) => {
            println!("state={:?} version={} tailnet={:?}", st.state(), st.version, st.current_tailnet.as_ref().map(|t| &t.name));
            if let Some(s) = &st.self_node { println!("self={} ips={:?}", s.display_name(), s.tailscale_ips); }
            for p in st.sorted_peers() {
                println!("  {:<24} {:<8} online={} exit_opt={} taildrop={} {}", p.display_name(), p.os, p.online, p.exit_node_option, p.can_receive_files(), p.connection_summary());
            }
        }
        Err(e) => println!("status error: {e}"),
    }
    match c.prefs().await { Ok(p) => println!("prefs: corp_dns={} route_all={} exit={:?} ops={:?}", p.corp_dns, p.route_all, p.exit_node_id, p.operator_user), Err(e) => println!("prefs error: {e}") }
    match c.profiles().await { Ok(p) => println!("profiles: {}", p.len()), Err(e) => println!("profiles error: {e} (access_denied={})", e.is_access_denied()) }
    match c.file_targets().await { Ok(t) => println!("file targets: {:?}", t.iter().map(|t| t.node.display_name()).collect::<Vec<_>>()), Err(e) => println!("targets error: {e}") }
    match c.suggest_exit_node().await { Ok(s) => println!("suggested exit: {} {}", s.name, s.id), Err(e) => println!("suggest error: {e}") }
    let mut w = c.watch_ipn_bus_auto().await.expect("watch");
    for _ in 0..3 {
        match tokio::time::timeout(std::time::Duration::from_secs(3), w.next()).await {
            Ok(Ok(Some(n))) => println!("notify: state={:?} prefs={} health={} suggested={:?} affects={}", n.backend_state(), n.prefs.is_some(), n.health.as_ref().map(|h| h.warnings.len()).unwrap_or(0), n.suggested_exit_node, n.affects_status()),
            Ok(other) => { println!("watch end: {:?}", other.err()); break; }
            Err(_) => { println!("(no more notifications in 3s)"); break; }
        }
    }
}
