//! A single, initially silent H.264 track. The session owner authenticates the
//! browser on the reliable channel before attaching the user's selected window.
//! There is no display fallback, pointer stream, or window enumeration here.
use super::*;
use oink_foundation::window_share::WindowInfo;

const CHANNEL: &str = "meldow-phone";
const MAX_MESSAGE: usize = 8 * 1024;
const SEND_TIMEOUT: Duration = Duration::from_secs(2);

pub struct PhoneChannel {
    channel: Arc<dyn DataChannel>,
    state: Arc<State>,
}

impl fmt::Debug for PhoneChannel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PhoneChannel").finish_non_exhaustive()
    }
}

fn text_message(is_text: bool, data: &[u8]) -> Result<&str> {
    ensure!(is_text && data.len() <= MAX_MESSAGE, "invalid phone message");
    std::str::from_utf8(data).context("invalid phone message text")
}

impl PhoneChannel {
    pub async fn recv(&self) -> Result<String> {
        loop {
            let event = tokio::select! {
                _ = self.state.closed() => bail!("phone connection ended"),
                event = self.channel.poll() => event,
            };
            match event {
                Some(DataChannelEvent::OnMessage(message)) => {
                    return Ok(text_message(message.is_string, &message.data)?.to_owned());
                }
                Some(DataChannelEvent::OnError | DataChannelEvent::OnClosing | DataChannelEvent::OnClose) | None => {
                    bail!("phone channel ended")
                }
                _ => {}
            }
        }
    }

    pub async fn send(&self, text: &str) -> Result<()> {
        ensure!(text.len() <= MAX_MESSAGE, "phone message too large");
        tokio::select! {
            _ = self.state.closed() => bail!("phone connection ended"),
            result = tokio::time::timeout(SEND_TIMEOUT, self.channel.send_text(text)) => {
                result.context("phone channel write timed out")??;
                Ok(())
            }
        }
    }
}

#[derive(Debug)]
struct WindowFrames {
    visible: bool,
    revision: Option<u64>,
}

impl WindowFrames {
    fn push(&self, frames: &FrameQueue, frame: EncodedFrame) -> Result<()> {
        if self.visible && self.revision == Some(frame.geometry.revision) {
            frames.push(frame).map_err(anyhow::Error::msg)?;
        }
        Ok(())
    }

    fn set_visible(&mut self, frames: &FrameQueue, visible: bool) {
        self.visible = visible;
        // A delta may reference a picture intentionally skipped while hidden.
        frames.recover();
    }
}

#[derive(Debug)]
pub struct PhoneSender {
    sender: Sender,
    window: Arc<Mutex<WindowFrames>>,
}

impl PhoneSender {
    pub async fn new(peer: SocketAddr, on_error: ErrorCallback) -> Result<(Self, PhoneChannel)> {
        let bind = crate::route::media_bind_address(peer)?;
        let sender = Sender::new(bind, Arc::new(|_| {}), on_error, None).await?;
        let transport = &sender.transport;
        // A window that stands still is not sent again. If its last picture is
        // lost, the phone would keep the one before and still be connected.
        transport.state.starts_over.store(true, Ordering::Relaxed);
        // The default in-band channel is ordered and reliable. Its first
        // incoming message also proves that a static first IDR can be received.
        let channel = PhoneChannel {
            channel: transport.connection.create_data_channel(CHANNEL, None).await?,
            state: Arc::clone(&transport.state),
        };
        let window = Arc::new(Mutex::new(WindowFrames {
            visible: true,
            revision: None,
        }));
        Ok((Self { sender, window }, channel))
    }

    pub async fn offer(&self) -> Result<String> {
        self.sender.offer().await
    }

    pub async fn answer(&self, sdp: String) -> Result<()> {
        self.sender.answer(sdp).await
    }

    /// Call on a blocking worker only after verifying the browser's first
    /// message and revalidating this window against the local selection.
    pub fn start(&self, window: &WindowInfo, geometry: WindowGeometry) -> Result<()> {
        let state = &self.sender.transport.state;
        state.check_open()?;
        ensure!(window.valid() && geometry.valid(), "invalid phone window");
        {
            let mut selection = lock(&self.window);
            ensure!(selection.revision.is_none(), "phone window already selected");
            selection.revision = Some(geometry.revision);
        }
        let selection = Arc::clone(&self.window);
        let frames = Arc::clone(&self.sender.frames);
        let capture_state = Arc::clone(state);
        let errors = Arc::clone(state);
        let session = capture::start_window_only(
            window,
            geometry,
            Arc::new(move |frame| {
                let result = lock(&selection).push(&frames, frame);
                if let Err(error) = result {
                    capture_state.fail(error.to_string());
                }
            }),
            Arc::new(move |error| errors.fail(error)),
        )?;
        let mut owner = lock(&self.sender.capture);
        state.check_open()?;
        *lock(&state.size) = (geometry.width, geometry.height);
        if !lock(&self.window).visible {
            session.set_window_visible(false);
        } else if self.sender.frames.queued.load(Ordering::Relaxed) > 0
            && lock(&self.sender.frames.state).chain != Chain::Ready
        {
            // A static source can finish its only frame before the capture
            // handle is installed. If a transport reset discarded that IDR,
            // the media task could not yet ask for its replacement.
            session.request_keyframe();
        }
        *owner = Some(Arc::new(session));
        self.sender.frames.changed.notify_one();
        Ok(())
    }

    pub fn resize(&self, geometry: WindowGeometry) -> Result<()> {
        self.sender.transport.state.check_open()?;
        let capture = lock(&self.sender.capture)
            .clone()
            .context("phone capture is not running")?;
        {
            let mut selection = lock(&self.window);
            ensure!(
                geometry.valid() && selection.revision.is_some_and(|previous| geometry.revision > previous),
                "invalid phone window revision"
            );
            selection.revision = Some(geometry.revision);
            self.sender.frames.recover();
        }
        // The callback may deliver the first new-size picture during resize.
        // Release the selection lock first and never flush the queue afterwards.
        capture.resize(geometry)?;
        *lock(&self.sender.transport.state.size) = (geometry.width, geometry.height);
        Ok(())
    }

    pub fn set_visible(&self, visible: bool) {
        let owner = lock(&self.sender.capture);
        {
            let mut selection = lock(&self.window);
            if selection.visible == visible {
                return;
            }
            selection.set_visible(&self.sender.frames, visible);
        }
        if let Some(capture) = owner.as_ref() {
            capture.set_window_visible(visible);
        }
    }

    pub async fn close(&self) {
        self.sender.close().await;
    }

    /// Synthetic video for the hosted browser trial. No capture resources.
    #[cfg(feature = "test-support")]
    pub fn fixture_frame(&self, frame: EncodedFrame) -> Result<()> {
        self.sender.transport.state.check_open()?;
        let mut selection = lock(&self.window);
        selection.revision = Some(frame.geometry.revision);
        selection.push(&self.sender.frames, frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_bounded_utf8_text_is_delivered() {
        assert_eq!(text_message(true, "安卓".as_bytes()).unwrap(), "安卓");
        assert!(text_message(true, &[0xff]).is_err());
        assert!(text_message(false, b"ok").is_err());
        assert!(text_message(true, &[b'a'; MAX_MESSAGE + 1]).is_err());
    }

    #[test]
    fn returning_to_a_hidden_window_waits_for_the_current_keyframe() -> Result<()> {
        use super::super::tests::frame;
        let frames = FrameQueue::default();
        let mut selection = WindowFrames {
            visible: true,
            revision: None,
        };
        selection.push(&frames, frame(true))?;
        assert!(frames.pop().is_none());
        selection.revision = Some(1);
        selection.push(&frames, frame(true))?;
        assert!(frames.pop().is_some());
        selection.push(&frames, frame(false))?;
        selection.set_visible(&frames, false);
        selection.push(&frames, frame(true))?;
        assert!(frames.pop().is_none());
        selection.set_visible(&frames, true);
        selection.revision = Some(2);
        selection.push(&frames, frame(true))?;
        let mut delta = frame(false);
        delta.geometry.revision = 2;
        selection.push(&frames, delta)?;
        assert!(frames.pop().is_none());
        let mut keyframe = frame(true);
        keyframe.geometry.revision = 2;
        selection.push(&frames, keyframe)?;
        assert!(frames.pop().is_some());
        Ok(())
    }

    #[tokio::test]
    async fn a_phone_starts_over_after_an_interruption() -> Result<()> {
        let peer = SocketAddr::from(([127, 0, 0, 1], 9));
        let (phone, channel) = PhoneSender::new(peer, Arc::new(|_| {})).await?;
        let state = Arc::clone(&phone.sender.transport.state);
        let handler = Handler(Arc::clone(&state));
        handler
            .on_connection_state_change(RTCPeerConnectionState::Connected)
            .await;
        state.check_open()?;
        handler
            .on_connection_state_change(RTCPeerConnectionState::Disconnected)
            .await;
        assert!(state.check_open().is_err());
        assert!(channel.recv().await.is_err());
        phone.close().await;
        Ok(())
    }

    #[tokio::test]
    async fn offering_one_track_and_a_channel_does_not_open_capture() -> Result<()> {
        let peer = SocketAddr::from(([127, 0, 0, 1], 9));
        let (phone, channel) = PhoneSender::new(peer, Arc::new(|_| {})).await?;
        let offer = phone.offer().await?;
        assert_eq!(offer.matches("m=video ").count(), 1);
        assert_eq!(offer.matches("m=application ").count(), 1);
        assert!(!offer.contains("m=audio "));
        assert!(offer.contains("profile-level-id=42e01f"));
        assert!(lock(&phone.sender.capture).is_none());
        assert_eq!(phone.sender.counters().sent, 0);
        phone.close().await;
        assert!(channel.recv().await.is_err());
        Ok(())
    }
}
