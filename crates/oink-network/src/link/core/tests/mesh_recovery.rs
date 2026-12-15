//! Four-member mesh recovery. Only interleave different physical links. Each
//! link's own ordering is preserved and no application address hints are used.
use super::*;

fn ready_edges(edges: &[(usize, usize)]) -> Rig {
    let mut rig = Rig::new(4);
    for &(a, b) in edges {
        rig.connect(a, b);
        rig.pump();
        rig.ready(a, b);
    }
    rig
}

fn search(rig: &mut Rig, from: usize, to: usize) {
    let peer = rig.peer(to);
    rig.nodes[from]
        .dial(peer, vec![], DialMode::PreferDirect, rig.now)
        .unwrap();
}

fn assert_installed(rig: &Rig) {
    let a = rig.nodes[0]
        .peer_link(rig.peer(3))
        .expect("coordinator did not install the missing edge");
    let b = rig.nodes[3]
        .peer_link(rig.peer(0))
        .expect("follower rejected the nominated installation");
    let left = &rig.nodes[0].links[&a];
    let right = &rig.nodes[3].links[&b];
    assert!(left.installed && right.installed);
    assert!(left.wire.path_id == right.wire.path_id);
}

/// The follower sends via both common neighbors. Optionally the coordinator
/// searches too. Delay relay 1's winning Install and relay 2's requests.
fn race(simultaneous: bool) -> (Rig, Vec<(usize, Effect)>) {
    let mut rig = ready_edges(&[(0, 1), (0, 2), (1, 2), (1, 3), (2, 3)]);
    if simultaneous {
        search(&mut rig, 0, 3);
    }
    search(&mut rig, 3, 0);
    let mut held = vec![];
    rig.pump_holding(&mut held, |node, effect| {
        let Effect::Control { message, .. } = effect else {
            return false;
        };
        matches!(
            (node, message.as_ref()),
            (
                2,
                LinkMsg::PathRequest {
                    reservation: Some(_),
                    ..
                }
            ) | (1, LinkMsg::PathInstall(_))
        )
    });
    assert_eq!(held.len(), if simultaneous { 3 } else { 2 });
    let install = &rig.nodes[0].links[&rig.link(0, 3)];
    assert!(!install.installed);
    assert!(install.wire.request_id.source_boot == rig.nodes[3].boot);
    let chosen = rig.nodes[3].nominations.get(&rig.peer(0)).expect("winning nomination");
    assert!(Some(chosen.reservation) == install.wire.reservation);
    (rig, held)
}

fn deliver(rig: &mut Rig, held: &mut Vec<(usize, Effect)>, target: Option<usize>) {
    let index = held
        .iter()
        .position(|(_, effect)| {
            let Effect::Control { message, .. } = effect else {
                return false;
            };
            match (target, message.as_ref()) {
                (Some(n), LinkMsg::PathRequest { target, .. }) => *target == rig.peer(n),
                (None, LinkMsg::PathInstall(_)) => true,
                _ => false,
            }
        })
        .expect("expected in-flight message");
    let (node, effect) = held.remove(index);
    rig.nodes[node].effects.push_back(effect);
    // A reply can itself travel down a link with an earlier message held.
    // Queue those replies behind it instead of letting them overtake it.
    let blocked: Vec<_> = held
        .iter()
        .filter_map(|(n, e)| match e {
            Effect::Control { connection, .. } => Some((*n, *connection)),
            _ => None,
        })
        .collect();
    rig.pump_holding(
        held,
        |n, e| matches!(e, Effect::Control { connection, .. } if blocked.contains(&(n, *connection))),
    );
}

#[test]
fn nomination_installs_before_late_requests_without_losing_the_live_path() {
    let (mut rig, mut held) = race(true);
    deliver(&mut rig, &mut held, None);
    deliver(&mut rig, &mut held, Some(3));
    deliver(&mut rig, &mut held, Some(0));
    assert_installed(&rig);
}

#[test]
fn opposite_request_cannot_replace_the_coordinators_nomination() {
    let (mut rig, mut held) = race(true);
    // The follower has already accepted relay 1's nomination. A delayed copy
    // of the opposite request arrives on relay 2 before relay 1's Install.
    deliver(&mut rig, &mut held, Some(3));
    deliver(&mut rig, &mut held, None);
    assert_installed(&rig);
}

#[test]
fn cancel_on_losing_relay_cannot_revoke_the_winner() {
    // No second dial is needed to reproduce the cross-route cancellation.
    let (mut rig, mut held) = race(false);
    // The coordinator already started installing on relay 1. It cancels
    // relay 2's late copy of the same request, which uses another reservation.
    deliver(&mut rig, &mut held, Some(0));
    deliver(&mut rig, &mut held, None);
    assert_installed(&rig);
}

#[test]
fn arbiter_initiated_search_accepts_cancellation_only_from_its_selected_relay() {
    for lost_relay in [2, 1] {
        let mut rig = ready_edges(&[(0, 1), (0, 2), (1, 2), (1, 3), (2, 3)]);
        search(&mut rig, 0, 3);
        let mut held = vec![];
        // Stop before the reservation receives Install. Losing the upstream
        // hop now causes that relay to send a genuine request cancellation.
        rig.pump_holding(&mut held, |n, e| {
            n == 0
                && matches!(e, Effect::Control { message, .. } if matches!(message.as_ref(), LinkMsg::PathInstall(_)))
        });
        assert_eq!(held.len(), 1);
        let coordinator = rig.peer(0);
        let chosen = rig.nodes[3].nominations[&coordinator];
        assert!(chosen.request.id.source_boot == rig.nodes[0].boot);
        assert!(chosen.reservation.relay == rig.nodes[1].boot);
        let upstream = rig.nodes[lost_relay].ready_direct(coordinator).unwrap();
        rig.nodes[lost_relay].connection_lost(upstream, rig.now);
        rig.pump();
        if lost_relay == 1 {
            assert!(!rig.nodes[3].nominations.contains_key(&coordinator));
            assert!(rig.nodes[3].peer_link(coordinator).is_none());
        } else {
            deliver(&mut rig, &mut held, None);
            assert_installed(&rig);
        }
    }
}

#[test]
fn selected_nomination_cannot_survive_expiry_or_the_loss_of_its_local_hop() {
    for expire in [true, false] {
        let (mut rig, mut held) = race(false);
        let coordinator = rig.peer(0);
        let chosen = rig.nodes[3].nominations[&coordinator];
        if expire {
            rig.now = chosen.request.deadline;
            rig.nodes[3].relay_tick(rig.now);
            deliver(&mut rig, &mut held, None);
        } else {
            rig.nodes[3].connection_lost(chosen.reservation.source_connection, rig.now);
        }
        assert!(!rig.nodes[3].nominations.contains_key(&coordinator));
        assert!(rig.nodes[3].peer_link(coordinator).is_none());
    }
}

fn cutover_opens_route(a: usize, b: usize) {
    let mut rig = ready_edges(&[(0, 1), (1, 2), (2, 3)]);
    search(&mut rig, a, b);
    rig.pump();
    rig.ready(a, b);
    let left = rig.link(a, b);
    let right = rig.link(b, a);
    assert!(matches!(rig.nodes[a].links[&left].path(), LinkPath::Relayed { .. }));

    // No single relay can yet reach both ends. The original search should
    // complete within its budget as soon as one more edge becomes direct.
    search(&mut rig, 0, 3);
    rig.pump();
    assert!(rig.nodes[0].peer_link(rig.peer(3)).is_none());
    assert_eq!(rig.nodes[1].pending_relay.len(), 1);

    rig.connect(a, b);
    rig.pump();
    rig.nodes[a].drained(left);
    rig.nodes[b].drained(right);
    rig.pump();
    assert_eq!(rig.nodes[a].links[&left].path(), LinkPath::Direct);
    assert_eq!(rig.nodes[b].links[&right].path(), LinkPath::Direct);
    assert_installed(&rig);
}

#[test]
fn source_reuses_live_search_when_cutover_creates_a_direct_neighbor() {
    cutover_opens_route(0, 2);
}

#[test]
fn relay_replays_deferred_request_when_cutover_reaches_its_target() {
    cutover_opens_route(1, 3);
}
