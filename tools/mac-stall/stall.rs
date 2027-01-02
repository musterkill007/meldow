//! Throwaway: two computers whose network stands still for a while.
use super::*;
use crate::api::pairing;
use oink_foundation::DeviceId;
use serde_json::{Value, json};
use std::net::{Ipv4Addr, SocketAddr};

mod air;
#[cfg(target_os = "macos")]
mod session;
mod tale;
use air::{Air, Weather};

fn found(what: &str, found: Value) {
    println!("{}", json!({"what": what, "found": found}));
}

async fn rest(seconds: f64) {
    tokio::time::sleep(Duration::from_secs_f64(seconds)).await;
}

/// Pairs both at an address of the network between them.
async fn join<B: AgentApi + Clone + 'static>(a: &Node, b: &B, id: DeviceId, address: SocketAddr, number: usize) {
    let query = common::query_at(a, id, address).await;
    let target = pairing::PairTarget::PreparedQuery {
        query_id: query.query_id,
        generation: query.generation,
    };
    let operation = format!("00000000-0000-4000-8000-0000abcd{number:04}");
    let started = api(a, move |node| node.start_pairing(operation, target)).await.unwrap();
    let pairing::PairReply::Value(pairing::Started::Started { pair_id }) = started else {
        panic!("the pairing did not start")
    };
    let mine = || {
        let sessions = a.pairings().unwrap().sessions;
        sessions.into_iter().find(|session| session.id == pair_id).unwrap()
    };
    let theirs = || {
        let sessions = b.pairings().unwrap().sessions;
        sessions.into_iter().find(|session| session.id == pair_id)
    };
    let request = || {
        let requests = b.pairings().unwrap().requests;
        requests.into_iter().find(|request| request.id == pair_id)
    };
    wait_for("the request on the other side", 30., || request().is_some()).await;
    let (other, request, before) = (b.clone(), request().unwrap(), mine().revision);
    let accepted = tokio::task::spawn_blocking(move || other.accept_pairing(request.id, request.revision));
    accepted.await.unwrap().unwrap();
    wait_for("the acceptance", 30., || mine().phase == 1 && mine().revision > before).await;
    let code = a.pairing_code(pair_id.clone()).unwrap().six_digits;
    wait_for("the code field", 30., || {
        theirs().is_some_and(|session| session.phase == 2)
    })
    .await;
    let (other, pair, revision) = (b.clone(), pair_id.clone(), theirs().unwrap().revision);
    let submitted = tokio::task::spawn_blocking(move || other.submit_pairing_code(pair, revision, 1, code));
    submitted.await.unwrap().unwrap();
    wait_for("the pairing", 60., || {
        let members = a.group().unwrap().members;
        members.iter().any(|member| !member.is_self && member.reachable)
    })
    .await;
}

fn linked(node: &Node, peer: DeviceId) -> bool {
    node.links().is_ok_and(|links| links.links().ready(peer))
}

/// Nothing but the control connection of two computers: what a break of each length does to it.
async fn breaks(number: usize, list: Vec<f64>) {
    let a = start(&format!("viewer-{number}"), 0).await;
    let b = start(&format!("source-{number}"), 0).await;
    let air = Air::new(Ipv4Addr::LOCALHOST);
    let own = |dev: &Dev| SocketAddr::from((Ipv4Addr::LOCALHOST, dev.node.network_info().unwrap().port));
    let (to_a, to_b) = (air.door(own(&a), 0), air.door(own(&b), 0));
    crate::trial_wire::set(a.node.id(), b.node.id(), to_b);
    crate::trial_wire::set(b.node.id(), a.node.id(), to_a);
    join(&a.node, &b.node, b.node.id(), to_b, number).await;
    let both = || linked(&a.node, b.node.id()) && linked(&b.node, a.node.id());
    for (turn, seconds) in list.into_iter().enumerate() {
        let steady = wait_steady(&both, 40.).await;
        // The heartbeat of the connection is somewhere else every time.
        rest(2.5 + 0.137 * (turn % 7) as f64).await;
        let start = Instant::now();
        air.set(Weather::Still);
        let (mut lost_a, mut lost_b, mut end, mut back) = (None, None, None, None);
        while end.is_none_or(|end: Instant| {
            let since = end.elapsed().as_secs_f64();
            // A connection that is still there may be given up a moment later.
            since < 2.5 || (back.is_none() && since < 45.)
        }) {
            rest(0.004).await;
            let now = Instant::now();
            if end.is_none() && now - start >= Duration::from_secs_f64(seconds) {
                air.set(Weather::Clear);
                end = Some(now);
            }
            if lost_a.is_none() && !linked(&a.node, b.node.id()) {
                lost_a = Some(now);
            }
            if lost_b.is_none() && !linked(&b.node, a.node.id()) {
                lost_b = Some(now);
            }
            if end.is_none() || !both() {
                back = None;
            } else if back.is_none() && (lost_a.is_some() || lost_b.is_some()) {
                back = Some(now);
            }
        }
        let after = |at: Option<Instant>, from: Instant| at.map(|at| at.duration_since(from).as_millis() as u64);
        let lost = lost_a.is_some() || lost_b.is_some();
        found(
            &format!("control pair {number} still for {seconds} s"),
            json!({
                "right": steady && (!lost || back.is_some()), "lost": lost,
                "lost_at_viewer_ms": after(lost_a, start), "lost_at_source_ms": after(lost_b, start),
                "back_ms": after(back, end.unwrap()),
            }),
        );
    }
    a.node.shutdown().await;
    b.node.shutdown().await;
}

/// Connected for a whole second, or not within the limit.
async fn wait_steady(ready: &(impl Fn() -> bool + Sync), limit: f64) -> bool {
    let began = Instant::now();
    let mut since = None;
    while began.elapsed().as_secs_f64() < limit {
        match (ready(), since) {
            (true, None) => since = Some(Instant::now()),
            (true, Some(at)) if at.elapsed() > Duration::from_secs(1) => return true,
            (false, _) => since = None,
            _ => {}
        }
        rest(0.01).await;
    }
    false
}

#[test]
#[ignore = "takes minutes"]
fn control_comes_back() {
    let short = [1., 1.25, 1.5, 1.75, 2., 2.5];
    let long = [3., 6., 10., 20.];
    let pairs = [short.repeat(3), short.repeat(3), long.repeat(2), long.repeat(2)];
    let running: Vec<_> = pairs
        .into_iter()
        .enumerate()
        .map(|(number, list)| {
            std::thread::spawn(move || {
                let runtime = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                    .unwrap();
                runtime.block_on(breaks(number, list));
            })
        })
        .collect();
    for pair in running {
        if pair.join().is_err() {
            println!("   a pair ended early");
        }
    }
}
