//! A live display-extension session grants an origin change on one screen.
//! General native arrangement remains governed by the owner's preference.
use super::{model, types::*};
use crate::{
    api::{DeviceKey, ScreenKey},
    node::Node,
};
use oink_display::arrangement;
use oink_foundation::session::BootPair;
use oink_foundation::window_share::{
    DISPLAY_CAPABILITY, DISPLAY_KEY_CAPABILITY, WindowDirection, WindowSession, WindowState, valid_session_id,
    valid_source_display_key,
};
use oink_network::link::{LinkPath, LinkState};

const PREFIX: &str = "ext1.";

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Binding {
    session: String,
    boots: BootPair,
    pub screen: ScreenKey,
    viewer: DeviceKey,
}

impl Binding {
    fn for_session(local: DeviceKey, view: &WindowSession, boots: BootPair) -> Option<Self> {
        if !view.display
            || view.state != WindowState::Ready
            || view.error.is_some()
            || view.peer == local.0
            || !valid_session_id(&view.id)
            || !view.geometry.valid()
        {
            return None;
        }
        let display = view
            .source_display_key
            .as_deref()
            .filter(|key| valid_source_display_key(key))?;
        let (device, viewer) = match view.direction {
            WindowDirection::Source => (local, DeviceKey(view.peer)),
            WindowDirection::Viewer => (DeviceKey(view.peer), local),
        };
        Some(Self {
            session: view.id.clone(),
            boots,
            screen: ScreenKey {
                device,
                display: display.into(),
            },
            viewer,
        })
    }

    /// A caller-specific digest fits the existing 128-byte native token field.
    /// The first digest stays stable across moves for history. The second also
    /// binds the exact current mode, geometry, mirror set and primary display.
    pub(super) fn token(&self, requester: DeviceKey, native: &str) -> Option<String> {
        if native.is_empty() || (requester != self.screen.device && requester != self.viewer) {
            return None;
        }
        let scope = model::hash(&(PREFIX, &self.session, self.boots, &self.screen, self.viewer, requester));
        Some(format!("{PREFIX}{}.{}", &scope[..32], model::hash(&(&scope, native))))
    }
}

impl Node {
    /// Project onto the display that is actually being captured on this Mac.
    /// Other virtual displays must never acquire a preview or an edit grant.
    pub(crate) fn projected_extension(&self) -> Option<String> {
        let binding = self.active_extension(self.id().into())?;
        (binding.screen.device.0 == self.id()).then_some(binding.screen.display)
    }

    pub(super) fn active_extension(&self, requester: DeviceKey) -> Option<Binding> {
        // Take a copy, so no session lock spans a config read or an OS call.
        let sessions = self.inner.window_share.get().map(|h| h.sessions());
        #[cfg(test)]
        let sessions = crate::node::lock(&self.inner.profiles.extension_fixture)
            .clone()
            .map(|session| vec![session])
            .or(sessions);
        let sessions = sessions?;
        let mut matching = sessions.iter().filter(|s| {
            s.display
                && s.state == WindowState::Ready
                && s.error.is_none()
                && (requester.0 == self.id() || requester.0 == s.peer)
        });
        let session = matching.next()?;
        if matching.next().is_some() {
            return None;
        }
        let config = self.link_config().ok()?;
        let applied = config.applied();
        if applied.paused || applied.emergency || !applied.members.contains(&session.peer) {
            return None;
        }
        let links = self.links().ok()?.links();
        let link = links.by_peer(session.peer)?;
        let boots = BootPair::new(self.boot(), link.peer_boot)?;
        let binding = Binding::for_session(self.id().into(), session, boots)?;
        if (requester != binding.screen.device && requester != binding.viewer)
            || link.peer_boot.device_id != session.peer
            || link.state != LinkState::Ready
            || link.path != LinkPath::Direct
            || !link.agreement.contains(DISPLAY_CAPABILITY)
            || (requester == binding.viewer && !link.agreement.contains(DISPLAY_KEY_CAPABILITY))
        {
            return None;
        }
        let members = config.members();
        let peer = members.members.iter().find(|m| m.device == session.peer && m.online)?;
        let facts = peer.facts.as_ref()?;
        if facts.boot().and_then(|b| oink_network::wire_identity::read_boot(&b)) != Ok(link.peer_boot)
            || facts.pause().ok()?.is_some_and(|p| p.paused() != Ok(false))
        {
            return None;
        }
        let owner = applied.owners.get(&binding.screen.device.0)?;
        if !owner.screen_shared || owner.screens.get(&binding.screen.display).is_some_and(|s| !s.enabled) {
            return None;
        }
        let source = members
            .members
            .iter()
            .find(|m| m.device == binding.screen.device.0 && m.online)?;
        let displays = source.facts.as_ref()?.displays().ok()?.0;
        let display = displays
            .iter()
            .find(|d| d.key().is_ok_and(|k| k.0 == binding.screen.display))?;
        // During a mode switch video geometry and the display inventory
        // converge separately. Never issue an edit against a mixed baseline.
        let bounds = display.bounds().ok()?;
        if !display.is_virtual().ok()?
            || display.is_primary().ok()?
            || bounds.w().ok()? != session.geometry.rect.width
            || bounds.h().ok()? != session.geometry.rect.height
        {
            return None;
        }
        Some(binding)
    }
}

pub(super) fn scoped(token: &str) -> bool {
    token.starts_with(PREFIX)
}

fn denied() -> ProfileError {
    ProfileError::new(ErrorCode::SettingDisabled, "Only the active extended display can move")
}

fn stale() -> ProfileError {
    ProfileError::new(
        ErrorCode::NativeChanged,
        "The extended display session or desktop changed",
    )
}

fn native(snapshot: &ArrangementSnapshot, device: DeviceKey) -> Option<&NativeState> {
    snapshot.native.iter().find(|n| n.device == device)
}

pub(super) fn has_scoped_edit(snapshot: &ArrangementSnapshot, devices: &[DeviceKey]) -> bool {
    devices
        .iter()
        .any(|device| native(snapshot, *device).is_some_and(|n| scoped(&n.token)))
}

/// Rebuild from the trusted current snapshot, taking just the proposed origin.
/// All other geometry, sharing and visibility must remain unchanged.
pub(super) fn move_one(
    current: &ArrangementSnapshot,
    screen: &ScreenKey,
    proposed: &NativeState,
) -> Result<ArrangementSnapshot> {
    let mut candidate = current.clone();
    let desktop = candidate
        .native
        .iter_mut()
        .find(|n| n.device == screen.device)
        .ok_or_else(stale)?;
    if desktop.primary == *screen
        || !model::screen_shared(current, screen.device)
        || current.disabled.iter().any(|d| d.screen == *screen && d.disabled)
    {
        return Err(denied());
    }
    let moving = desktop
        .screens
        .iter_mut()
        .find(|s| s.screen == *screen)
        .ok_or_else(stale)?;
    moving.origin = proposed
        .screens
        .iter()
        .find(|s| s.screen == *screen)
        .ok_or_else(stale)?
        .origin;
    if !model::same_native(desktop, proposed) {
        return Err(denied());
    }
    arrangement::validate_rectangles(&model::native_rects(desktop))
        .map_err(|_| ProfileError::new(ErrorCode::Disconnected, "Invalid extended display position"))?;
    if model::overlaps_other_device(&candidate, screen) {
        return Err(ProfileError::new(
            ErrorCode::NoValidPlacement,
            "Another device occupies this position",
        ));
    }
    Ok(candidate)
}

/// Handle restricted edits and undo/redo before the general profile restore
/// algorithm, which can re-anchor screens and move other devices.
pub(super) fn restricted_plan(
    current: &ArrangementSnapshot,
    target: &ArrangementSnapshot,
    devices: &[DeviceArrangementState],
    native_devices: &[DeviceKey],
    history_from: Option<&ArrangementSnapshot>,
) -> Result<Option<model::RestorePlan>> {
    if !has_scoped_edit(current, native_devices)
        && !has_scoped_edit(target, native_devices)
        && !history_from.is_some_and(|from| has_scoped_edit(from, native_devices))
    {
        return Ok(None);
    }
    let [device] = native_devices else { return Err(denied()) };
    let screen = devices
        .iter()
        .find(|d| d.device == *device && d.availability == Availability::Ready && !d.sync_system_arrangement)
        .and_then(|d| d.editable_extension.as_ref())
        .filter(|screen| screen.device == *device)
        .ok_or_else(denied)?;
    let live = native(current, *device).ok_or_else(stale)?;
    let requested = native(target, *device).ok_or_else(stale)?;
    if !scoped(&live.token) {
        return Err(stale());
    }
    if let Some(from) = history_from {
        if native(from, *device).is_none_or(|n| n.token != live.token)
            || !model::same_content(from, current)
            || requested.token.rsplit_once('.').map(|t| t.0) != live.token.rsplit_once('.').map(|t| t.0)
        {
            return Err(stale());
        }
    } else if requested.token != live.token {
        return Err(stale());
    }
    let snapshot = move_one(current, screen, requested)?;
    if target.active_profile_id != current.active_profile_id || !model::same_content(&snapshot, target) {
        return Err(denied());
    }
    Ok(Some(model::RestorePlan {
        snapshot,
        native_devices: vec![*device],
        adjustments: Vec::new(),
    }))
}
