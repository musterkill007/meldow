//! Only built into a test binary. The hosted trial never opens a real window.
use super::*;
use oink_foundation::window_share::WindowRect;
use oink_video::{capture::EncodedFrame, sender::PhoneSender};

pub(super) fn picture(revision: u64) -> (WindowInfo, WindowGeometry) {
    let rect = WindowRect {
        x: 0.,
        y: 0.,
        width: 640.,
        height: 360.,
    };
    let window = WindowInfo {
        id: 1,
        pid: 1,
        app_name: "Test".into(),
        title: "Test".into(),
        rect,
    };
    let geometry = WindowGeometry {
        revision,
        rect,
        width: 640,
        height: 360,
        rtp_timestamp: None,
    };
    (window, geometry)
}

pub(super) struct Feed(tokio::task::JoinHandle<()>);

impl Drop for Feed {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub(super) fn feed(sender: &Arc<PhoneSender>, geometry: WindowGeometry) -> Feed {
    let sender = Arc::downgrade(sender);
    Feed(tokio::spawn(async move {
        let data = include_bytes!("../../../oink-video/tests/fixtures/extended-display-640x360.h264");
        let mut starts: Vec<_> = data
            .windows(5)
            .enumerate()
            .filter(|(_, w)| w[..4] == [0, 0, 0, 1] && w[4] & 31 == 9)
            .map(|(i, _)| i)
            .collect();
        assert_eq!(starts.len(), 60);
        starts.push(data.len());
        let duration = Duration::from_millis(33);
        let mut tick = tokio::time::interval(duration);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        for pair in starts.windows(2).cycle() {
            tick.tick().await;
            let Some(sender) = sender.upgrade() else { return };
            let frame = EncodedFrame {
                data: data[pair[0]..pair[1]].to_vec(),
                geometry,
                timestamp: Instant::now(),
                duration,
            };
            if sender.fixture_frame(frame).is_err() {
                return;
            }
        }
    }))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "requires the companion browser in the isolated GitHub desktop"]
async fn hosted_sender() -> anyhow::Result<()> {
    assert_eq!(std::env::var("RUNNER_ENVIRONMENT")?, "github-hosted");
    let destination = std::path::PathBuf::from(std::env::var_os("MELDOW_TRIAL_INVITE").unwrap());
    assert!(destination.starts_with(std::env::var("RUNNER_TEMP")?));
    let visible = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let source = Source::Fixture(visible.clone());
    assert!(source.snapshot(1)?.is_none());
    let (active, task) = invitation(Ipv4Addr::LOCALHOST, source)?;
    let url = lock(&active.status).url.clone().unwrap();
    let temporary = destination.with_extension("tmp");
    std::fs::write(&temporary, url)?;
    std::fs::rename(temporary, destination)?;
    let run = async {
        let restore = async {
            while lock(&active.status).state != PhoneState::WaitingWindow {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            assert!(lock(&active.status).page_opened);
            assert!(lock(&active.status).url.is_none());
            tokio::time::sleep(Duration::from_secs(2)).await;
            visible.store(true, std::sync::atomic::Ordering::Release);
        };
        tokio::join!(task, restore);
    };
    tokio::time::timeout(Duration::from_secs(90), run).await?;
    assert_eq!(lock(&active.status).state, PhoneState::Ended);
    Ok(())
}
