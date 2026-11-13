//! Decodes and presents the Mac encoder's fixture in a window of its own, with
//! no Mac and no network: `cargo run -p oink-present --example present_probe`.
//! Prints what was decoded and presented and how long each stage took, and
//! exits with a failure if hardware decoding or presentation does not work.

#[cfg(not(windows))]
fn main() {
    eprintln!("present_probe runs on Windows only");
}

#[cfg(windows)]
fn main() -> anyhow::Result<()> {
    probe::run()
}

#[cfg(windows)]
mod probe {
    use anyhow::{Context, Result, bail, ensure};
    use oink_present::{Event, Frame, Presenter, Rect, Window};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, MSG, PM_REMOVE,
        PeekMessageW, RegisterClassW, SW_SHOWNOACTIVATE, ShowWindow, TranslateMessage, WNDCLASSW, WS_CLIPCHILDREN,
        WS_OVERLAPPEDWINDOW,
    };
    use windows::core::w;

    const FIXTURE: &[u8] = include_bytes!("../../oink-video/tests/fixtures/extended-display-640x360.h264");
    const FRAME: Duration = Duration::from_micros(16_667);
    /// The fixture's sequence parameter set, and what the receiver turns it
    /// into before decoding: the same picture, declared to need no reordering.
    /// `oink-video` checks that its rewrite produces exactly these bytes.
    const SPS: [u8; 10] = [0x27, 0x42, 0xc0, 0x1f, 0xab, 0x40, 0x50, 0x17, 0xfc, 0xa8];
    const SPS_AS_RECEIVED: [u8; 15] = [
        0x27, 0x42, 0xc0, 0x1f, 0xab, 0x40, 0x50, 0x17, 0xfc, 0xb0, 0x0d, 0xa0, 0x88, 0x46, 0xa0,
    ];

    /// The fixture's access units; each begins at an access unit delimiter.
    /// `as_received` gives the keyframe the parameter set a session delivers.
    fn frames(as_received: bool) -> Result<Vec<Vec<u8>>> {
        let mut starts: Vec<usize> = FIXTURE
            .windows(4)
            .enumerate()
            .filter(|(_, window)| *window == [0, 0, 0, 1])
            .map(|(index, _)| index)
            .collect();
        starts.push(FIXTURE.len());
        let mut frames: Vec<Vec<u8>> = Vec::new();
        for pair in starts.windows(2) {
            let nal = &FIXTURE[pair[0] + 4..pair[1]];
            if nal[0] & 0x1f == 9 {
                frames.push(Vec::new());
            } else if let Some(frame) = frames.last_mut() {
                frame.extend_from_slice(&[0, 0, 0, 1]);
                frame.extend_from_slice(if as_received && nal == SPS {
                    &SPS_AS_RECEIVED
                } else {
                    nal
                });
            }
        }
        ensure!(frames.len() == 60, "fixture has {} frames", frames.len());
        let rewritten = frames[0]
            .windows(SPS_AS_RECEIVED.len())
            .any(|window| window == SPS_AS_RECEIVED);
        ensure!(
            rewritten == as_received,
            "the fixture's parameter set is not the expected one"
        );
        Ok(frames)
    }

    extern "system" fn procedure(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        // SAFETY: default handling of this window's own messages.
        unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
    }

    fn pump() {
        let mut message = MSG::default();
        // SAFETY: `message` is a valid out-pointer; this thread owns the windows.
        unsafe {
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }

    pub fn run() -> Result<()> {
        let seconds: u64 = std::env::args().nth(1).map_or(Ok(5), |value| value.parse())?;
        // SAFETY: plain window creation on this thread, which pumps its messages below.
        let parent = unsafe {
            let instance = GetModuleHandleW(None)?;
            let class = WNDCLASSW {
                lpfnWndProc: Some(procedure),
                hInstance: instance.into(),
                lpszClassName: w!("OinkPresentProbe"),
                ..Default::default()
            };
            ensure!(RegisterClassW(&class) != 0, "window class registration failed");
            let hwnd = CreateWindowExW(
                Default::default(),
                w!("OinkPresentProbe"),
                w!("Oink present probe"),
                WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                960,
                600,
                None,
                None,
                Some(instance.into()),
                None,
            )?;
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            hwnd
        };
        // What a session delivers decides the result; the encoder's own
        // parameter set is played too, to show what the rewrite changes here.
        let received = play(parent, "as received", &frames(true)?, seconds);
        let encoded = play(parent, "as encoded", &frames(false)?, seconds);
        pump();
        // SAFETY: destroying this thread's own window.
        unsafe { DestroyWindow(parent)? };
        let held = received?;
        if let Ok(encoded) = encoded {
            println!("decoder held at most {held} frames as received, {encoded} as encoded");
        }
        ensure!(
            held == 0,
            "the decoder returned each picture with its own frame (held {held})"
        );
        println!("ok");
        Ok(())
    }

    /// Plays `frames` in a loop at 60 fps for `seconds` and checks every
    /// picture. Returns the most frames the decoder held back.
    fn play(parent: HWND, name: &str, frames: &[Vec<u8>], seconds: u64) -> Result<u64> {
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&events);
        // As in the viewer: the window is created on its own thread, the pipeline
        // starts on another one while this thread keeps answering messages.
        let window = Window::create(parent.0 as isize)?;
        let starting = std::thread::spawn(move || {
            Presenter::start(window, Arc::new(move |event| sink.lock().unwrap().push(event)))
        });
        while !starting.is_finished() {
            pump();
            std::thread::sleep(Duration::from_millis(1));
        }
        let presenter = starting
            .join()
            .map_err(|_| anyhow::anyhow!("the pipeline start panicked"))?
            .context("native presentation is not available on this machine")?;
        let mut client = Default::default();
        // SAFETY: `parent` is this thread's live window.
        unsafe { GetClientRect(parent, &mut client)? };
        // Shown only once a picture exists, as the viewer does.
        let area = Rect {
            x: 0,
            y: 0,
            width: client.right - client.left,
            height: client.bottom - client.top,
        };
        presenter.place(area, false);

        let started = Instant::now();
        let mut sent = 0_u32;
        let mut visible = false;
        while started.elapsed() < Duration::from_secs(seconds) {
            let now = Instant::now();
            let index = sent as usize % frames.len();
            presenter.submit(Frame {
                data: frames[index].clone(),
                rtp_timestamp: sent.wrapping_mul(1500),
                keyframe: index == 0,
                width: 640,
                height: 360,
                first_packet: now,
                completed: now,
            });
            sent += 1;
            pump();
            if !visible && !events.lock().unwrap().is_empty() {
                presenter.place(area, true);
                visible = true;
            }
            std::thread::sleep(FRAME.saturating_sub(now.elapsed()));
        }
        std::thread::sleep(Duration::from_millis(200));
        pump();
        let stats = presenter.take_stats();
        drop(presenter);
        // The picture window closes once its pipeline has let go of it.
        std::thread::sleep(Duration::from_millis(200));
        pump();

        let events = events.lock().unwrap().clone();
        let presented: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                Event::Presented {
                    width,
                    height,
                    rtp_timestamp,
                } => Some((*width, *height, *rtp_timestamp)),
                _ => None,
            })
            .collect();
        println!(
            "{name}: sent {sent} frames in {seconds} s: decoded {}, presented {}, superseded {}, dropped {}, decoder held at most {}",
            stats.decoded, stats.presented, stats.superseded, stats.dropped, stats.decoder_held_max
        );
        println!(
            "{name}: per picture, mean / max ms: queue {:.2} / {:.2}, decode {:.2} / {:.2}, present {:.2} / {:.2}, total {:.2} / {:.2}",
            stats.queue.mean_ms(stats.presented),
            stats.queue.max_ms(),
            stats.decode.mean_ms(stats.decoded),
            stats.decode.max_ms(),
            stats.present.mean_ms(stats.presented),
            stats.present.max_ms(),
            stats.total.mean_ms(stats.presented),
            stats.total.max_ms(),
        );
        for event in &events {
            match event {
                Event::Failed(error) => bail!("{name}: presentation failed: {error}"),
                Event::KeyframeNeeded => bail!("{name}: the decoder lost its place on a clean stream"),
                Event::Presented { .. } => {}
            }
        }
        // Frames before a later keyframe of the same batch are skipped, never decoded.
        ensure!(
            stats.decoded + stats.dropped == u64::from(sent) && stats.decoded > 0,
            "{name}: every frame is decoded or skipped for a newer keyframe"
        );
        ensure!(
            presented.len() as u64 == stats.presented && stats.presented + stats.superseded == stats.decoded,
            "{name}: every decoded picture is presented or replaced by a newer one"
        );
        ensure!(
            presented
                .iter()
                .all(|(width, height, _)| (*width, *height) == (640, 360)),
            "{name}: pictures keep the stream's size"
        );
        ensure!(
            presented
                .windows(2)
                .all(|pair| pair[1].2.wrapping_sub(pair[0].2) < 0x8000_0000 && pair[1].2 != pair[0].2),
            "{name}: pictures are presented in order"
        );
        Ok(stats.decoder_held_max)
    }
}
