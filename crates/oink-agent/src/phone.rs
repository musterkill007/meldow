//! A test-build-only, one-window invitation. The phone never joins the device
//! group, gets a window directory or uses the desktop's general input route.
mod http;
mod input;
mod session;
#[cfg(all(test, feature = "phone-trial"))]
mod trial;

use crate::api::{ApiError, ApiResult, PhoneState, PhoneStatus};
use crate::node::{Node, lock};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use oink_foundation::window_share::{WindowGeometry, WindowInfo};
use oink_video::capture;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::watch;

const SCAN: Duration = Duration::from_secs(180);
const RECONNECT: Duration = Duration::from_secs(90);

pub(crate) fn supported(node: &Node) -> ApiResult<()> {
    if !env!("OINK_RELEASE_VERSION").ends_with("-test") || !node.inner.native_services {
        return Err(ApiError::Unsupported {
            message: "phone_unsupported".into(),
        });
    }
    Ok(())
}

pub(crate) fn addresses() -> Vec<Ipv4Addr> {
    let mut ips = oink_network::discovery::local_ipv4()
        .into_iter()
        .map(|(ip, _)| ip)
        .filter(Ipv4Addr::is_private)
        .collect::<Vec<_>>();
    ips.dedup();
    ips
}

fn problem(code: &'static str) -> ApiError {
    ApiError::Unavailable { message: code.into() }
}

fn unavailable() -> ApiError {
    problem("phone_window_unavailable")
}

fn network_changed(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => !ip.is_loopback() && !addresses().contains(&ip),
        IpAddr::V6(_) => true,
    }
}

pub(crate) fn windows(node: &Node) -> ApiResult<Vec<WindowInfo>> {
    supported(node)?;
    #[cfg(target_os = "macos")]
    if crate::agent_api::permission_state(node, crate::api::PermissionKind::ScreenRecording)
        != oink_foundation::input::PermissionState::Granted
    {
        return Err(problem("screen_recording_permission_required"));
    }
    capture::windows().map_err(|_| unavailable())
}

fn key() -> anyhow::Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|_| anyhow::anyhow!("phone invitation unavailable"))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

#[derive(Default)]
pub(crate) struct Host {
    current: Mutex<Option<Active>>,
}

struct Active {
    status: Arc<Mutex<PhoneStatus>>,
    cancel: watch::Sender<bool>,
}

impl Drop for Active {
    fn drop(&mut self) {
        self.cancel.send_replace(true);
    }
}

impl Host {
    pub(crate) fn status(&self) -> PhoneStatus {
        lock(&self.current)
            .as_ref()
            .map(|a| lock(&a.status).clone())
            .unwrap_or_default()
    }

    pub(crate) fn stop(&self) {
        lock(&self.current).take();
    }

    pub(crate) fn start(&self, node: &Node, id: u32, pid: i32, control: bool, address: &str) -> ApiResult<PhoneStatus> {
        supported(node)?;
        let mut current = lock(&self.current);
        if current.as_ref().is_some_and(|active| {
            matches!(
                lock(&active.status).state,
                PhoneState::Waiting
                    | PhoneState::Connecting
                    | PhoneState::WaitingWindow
                    | PhoneState::Live
                    | PhoneState::Paused
            )
        }) {
            return Err(problem("phone_busy"));
        }
        let ip = addresses()
            .into_iter()
            .find(|ip| ip.to_string() == address)
            .ok_or_else(|| problem("phone_address_changed"))?;
        if control && !input::available() {
            return Err(problem("phone_control_unavailable"));
        }
        let selected = windows(node)?
            .into_iter()
            .find(|w| w.valid() && w.id == id && w.pid == pid)
            .ok_or_else(unavailable)?;
        let source = Source::Desktop {
            node: Arc::downgrade(&node.inner),
            revision: node.pause_revision(),
            selected,
            control,
        };
        // Authorize the selected ID and owner now. Visibility is transient:
        // the picker itself can move the selected app off the current Space.
        // No capture begins until an authenticated viewer has a usable frame.
        if !source.allowed() {
            return Err(problem("phone_sharing_paused"));
        }
        let (active, task) = invitation(ip, source).map_err(|_| problem("phone_bind_failed"))?;
        let status = lock(&active.status).clone();
        *current = Some(active);
        node.inner.rt.spawn(task);
        Ok(status)
    }
}

/// Only the local picker can construct a desktop source. The hosted fixture
/// has no native window or keyboard and cannot be selected through IPC.
#[derive(Clone)]
enum Source {
    Desktop {
        node: std::sync::Weak<crate::node::Inner>,
        revision: u64,
        selected: WindowInfo,
        control: bool,
    },
    #[cfg(all(test, feature = "phone-trial"))]
    Fixture(Arc<trial::Window>),
}

impl Source {
    fn control(&self) -> bool {
        match self {
            Self::Desktop { control, .. } => *control,
            #[cfg(all(test, feature = "phone-trial"))]
            Self::Fixture(window) => window.control,
        }
    }

    fn title(&self) -> &str {
        match self {
            Self::Desktop { selected, .. } => &selected.app_name,
            #[cfg(all(test, feature = "phone-trial"))]
            Self::Fixture(_) => "Meldow",
        }
    }

    fn allowed(&self) -> bool {
        match self {
            Self::Desktop { node, revision, .. } => node.upgrade().is_some_and(|inner| {
                let owner = Node { inner };
                let stopping = *owner.stop_receiver().borrow();
                !stopping
                    && owner.pause_revision() == *revision
                    && !owner.fully_paused()
                    && !crate::window_share::source_paused(&owner)
                    && owner.input_backend().session_locked() != Some(true)
            }),
            #[cfg(all(test, feature = "phone-trial"))]
            Self::Fixture(_) => true,
        }
    }

    /// None means the *same* window can still come back. Never unminimize,
    /// reposition or activate another application to satisfy a phone request.
    fn snapshot(&self, revision: u64) -> anyhow::Result<Option<(WindowInfo, WindowGeometry)>> {
        match self {
            Self::Desktop { selected, .. } => {
                let Some(window) = capture::phone_window(selected) else {
                    // AX may not list a window on another Space. On a Mac the
                    // WindowServer record still verifies the original ID and PID.
                    #[cfg(target_os = "macos")]
                    if capture::shown_window(selected).is_some() {
                        return Ok(None);
                    }
                    anyhow::ensure!(
                        !matches!(capture::absence(selected), capture::Absence::Closed),
                        "window closed"
                    );
                    return Ok(None);
                };
                anyhow::ensure!(
                    window.id == selected.id && window.pid == selected.pid,
                    "window replaced"
                );
                Ok(capture::window_geometry(&window, revision).map(|geometry| (window, geometry)))
            }
            #[cfg(all(test, feature = "phone-trial"))]
            Self::Fixture(window) => Ok(window
                .visible
                .load(std::sync::atomic::Ordering::Acquire)
                .then(|| trial::picture(revision))),
        }
    }
}

struct Invitation {
    source: Source,
    status: Arc<Mutex<PhoneStatus>>,
    cancel: watch::Receiver<bool>,
    key: String,
    deadline: Instant,
    live: Option<session::Live>,
}

fn invitation(ip: Ipv4Addr, source: Source) -> anyhow::Result<(Active, impl Future<Output = ()> + Send + 'static)> {
    let listener = std::net::TcpListener::bind((ip, 0))?;
    listener.set_nonblocking(true)?;
    let key = key()?;
    let status = Arc::new(Mutex::new(PhoneStatus {
        state: PhoneState::Waiting,
        page_opened: false,
        url: Some(format!("http://{}/#{key}", listener.local_addr()?)),
        title: Some(source.title().into()),
        control: source.control(),
    }));
    let (cancel, revoked) = watch::channel(false);
    let mut invite = Invitation {
        source,
        status: status.clone(),
        cancel: revoked,
        key,
        deadline: Instant::now() + SCAN,
        live: None,
    };
    Ok((Active { status, cancel }, async move {
        let result = invite.run(listener).await.unwrap_or(PhoneState::Error);
        *lock(&invite.status) = PhoneStatus {
            state: result,
            ..PhoneStatus::default()
        };
    }))
}

impl Invitation {
    async fn run(&mut self, listener: std::net::TcpListener) -> anyhow::Result<PhoneState> {
        let bound = listener.local_addr()?.ip();
        let listener = tokio::net::TcpListener::from_std(listener)?;
        let status = self.status.clone();
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        let mut revoked = self.cancel.clone();
        let source = self.source.clone();
        let monitor = async move {
            let mut check = tokio::time::interval(Duration::from_millis(250));
            let mut network = tokio::time::interval(Duration::from_secs(2));
            loop {
                tokio::select! {
                    _ = revoked.changed() => break PhoneState::Ended,
                    _ = check.tick() => {
                        if !source.allowed() { break PhoneState::Ended; }
                    }
                    _ = network.tick() => {
                        if network_changed(bound) { break PhoneState::NetworkChanged; }
                    }
                }
            }
        };
        let outcome = tokio::select! {
            biased;
            state = monitor => Ok(state),
            result = http::serve(listener, tx, status) => result.map(|()| PhoneState::Ended),
            result = self.connections(&mut rx) => result,
        };
        // A blocking start or resize can outlive the future that awaited it.
        // Revoke the media path even if a worker still owns a sender reference.
        if let Some(live) = self.live.take() {
            live.end().await;
        }
        outcome
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invitation_is_short_enough_for_the_local_qr_and_never_debug_printed() {
        let a = key().unwrap();
        assert_eq!(a.len(), 43);
        assert_ne!(a, key().unwrap());
        let url = format!("http://192.168.255.255:65535/#{a}");
        assert!(url.len() <= 84);
        let status = PhoneStatus {
            url: Some(url),
            title: Some("private-title".into()),
            ..PhoneStatus::default()
        };
        let printed = format!("{status:?}");
        assert!(!printed.contains(&a) && !printed.contains("private-title"));
    }
}
