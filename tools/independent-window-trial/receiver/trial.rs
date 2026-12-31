//! Test-only signaling peer for an isolated desktop. The app's native rendering,
//! session attach, status events and window lifecycle are the production paths.
use anyhow::{Result, ensure};
use oink_agent::api::{ApiError, PermissionKind};
use oink_agent::config::UiLanguage;
use oink_foundation::DeviceId;
use oink_foundation::window_share::{
    ViewerSize, WindowDirection, WindowGeometry, WindowInfo, WindowRect, WindowSession, WindowState, WindowSurface,
    independent_slot,
};
use oink_video::{WindowSender, capture::EncodedFrame};
use std::{
    fs,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tauri::{AppHandle, Manager};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

// Only predefined stage names and eight-digit error codes leave this process.
// Never emit raw errors, SDP, paths, labels or machine details.
#[derive(Clone, Default, serde::Serialize)]
struct Diagnostics {
    steps: Vec<&'static str>,
    presenters: [Option<&'static str>; 4],
    gdi_blits: u64,
    gdi_zero_or_error: u64,
    lit_bitmaps: u64,
    lit_after_paint: u64,
    failed_at: Option<&'static str>,
    reason: Option<&'static str>,
    hresult: Option<String>,
}

static DIAG: Mutex<Diagnostics> = Mutex::new(Diagnostics {
    steps: Vec::new(),
    presenters: [None; 4],
    gdi_blits: 0,
    gdi_zero_or_error: 0,
    lit_bitmaps: 0,
    lit_after_paint: 0,
    failed_at: None,
    reason: None,
    hresult: None,
});
static FAILED: tokio::sync::Notify = tokio::sync::Notify::const_new();

pub(crate) fn route(label: &str, software: bool) {
    let Some(index) = slot_from_label(label) else { return };
    DIAG.lock().unwrap().presenters[index] = Some(if cfg!(target_os = "macos") {
        "mac_native"
    } else if software {
        "mf_software_gdi"
    } else {
        "mf_d3d11"
    });
}

pub(crate) fn mark(step: &'static str) {
    let mut diag = DIAG.lock().unwrap();
    if diag.steps.len() < 96 && diag.failed_at.is_none() {
        diag.steps.push(step);
    }
}

pub(crate) fn failure(step: &'static str, error: &str) {
    let mut diag = DIAG.lock().unwrap();
    if diag.failed_at.is_some() {
        return;
    }
    diag.failed_at = Some(step);
    diag.hresult = error.split("0x").skip(1).find_map(|suffix| {
        let digits = suffix.get(..8)?;
        if digits.as_bytes().iter().all(u8::is_ascii_hexdigit)
            && !suffix.as_bytes().get(8).is_some_and(u8::is_ascii_hexdigit)
        {
            Some(format!("0x{}", digits.to_ascii_uppercase()))
        } else {
            None
        }
    });
    let known = [
        ("no Direct3D 11 video device", "d3d11_device"),
        ("graphics device has no video support", "d3d11_video_device"),
        ("graphics context has no video support", "d3d11_video_context"),
        ("cannot be shared with the decoder", "d3d11_multithread"),
        ("Media Foundation is unavailable", "mf_startup"),
        ("COM could not be initialized", "com_startup"),
        ("H.264 decoder is not installed", "h264_unavailable"),
        ("H.264 decoder refused the graphics device", "h264_gpu_binding"),
        ("H.264 decoder refused the stream type", "h264_type"),
        ("H.264 decoder refused its NV12", "h264_nv12"),
        ("decoder offers no NV12", "mf_no_nv12"),
        ("decoder has no output type", "mf_output_type"),
        ("decoder has no output size", "mf_output_size"),
        ("output requirements unavailable", "mf_output_requirements"),
        ("invalid NV12 output dimensions", "nv12_dimensions"),
        ("invalid NV12 output allocation", "nv12_allocation"),
        ("truncated or inconsistent NV12", "nv12_truncated"),
        ("returned an empty surface", "nv12_empty"),
        ("could not release the decoded surface", "nv12_unlock"),
        ("qa-nv12-lock", "nv12_lock"),
        ("qa-nv12-buffer", "nv12_contiguous"),
        ("qa-bitmap", "nv12_conversion"),
        ("qa-publish", "paint_invalidate"),
        ("qa-mf-acceleration", "mf_acceleration"),
        ("qa-mf-latency", "mf_low_latency"),
        ("qa-mf-start", "mf_stream_start"),
        ("qa-mf-begin", "mf_stream_begin"),
        ("qa-mf-timestamp", "mf_sample_time"),
        ("qa-mf-sample", "mf_output_sample"),
        ("decoder rejected a frame", "mf_process_input"),
        ("decoder failed", "mf_process_output"),
        ("returned no picture", "mf_missing_picture"),
        ("returned pictures out of order", "mf_picture_order"),
        ("returned a picture nobody asked for", "mf_picture_timestamp"),
        ("does not match the presenter", "wrong_picture_format"),
        ("software H.264 decoder startup failed", "software_decoder_start"),
        ("software H.264 presenter startup failed", "software_presenter_start"),
        ("H.264 decoder", "h264_decode"),
        ("swap chain", "swap_chain"),
        ("could not be drawn", "video_processor"),
        ("could not be presented", "present"),
        ("not start in time", "presenter_timeout"),
        ("qa-gpu", "gpu_initialize"),
        ("qa-decoder", "decoder_initialize"),
        ("qa-output", "output_initialize"),
        ("viewer window closed", "window_closed"),
        ("window video offer", "offer"),
        ("window video answer", "answer"),
        ("slot already attached", "slot_taken"),
        ("permission", "permission"),
        ("WebView", "webview"),
    ];
    diag.reason = known
        .into_iter()
        .find_map(|(text, code)| error.contains(text).then_some(code));
    FAILED.notify_one();
}

const FRAME: Duration = Duration::from_micros(16_667);

#[derive(Default, Clone, Copy, serde::Serialize)]
pub(crate) struct Rate {
    pub samples: u64,
    pub presented: u64,
    pub decoded: u64,
    pub dropped: u64,
    pub scaled: u64,
    pub intervals_over_33ms: u64,
    pub worst_interval_p95_ms: f64,
}

static RATES: Mutex<[Rate; 4]> = Mutex::new(
    [Rate {
        samples: 0,
        presented: 0,
        decoded: 0,
        dropped: 0,
        scaled: 0,
        intervals_over_33ms: 0,
        worst_interval_p95_ms: 0.0,
    }; 4],
);

fn slot_from_label(label: &str) -> Option<usize> {
    let index = label.strip_prefix("viewer-")?.parse::<usize>().ok()?.checked_sub(1)?;
    (index < 4).then_some(index)
}

pub(crate) fn sample(label: &str, value: Rate) {
    let Some(index) = slot_from_label(label) else { return };
    if let Some(totals) = RATES.lock().unwrap().get_mut(index) {
        totals.samples += 1;
        totals.presented += value.presented;
        totals.decoded += value.decoded;
        totals.dropped += value.dropped;
        totals.scaled += value.scaled;
        totals.intervals_over_33ms += value.intervals_over_33ms;
        totals.worst_interval_p95_ms = totals.worst_interval_p95_ms.max(value.worst_interval_p95_ms);
    }
}

#[derive(Default, serde::Serialize)]
struct Report {
    diagnostics: Diagnostics,
    periods: Vec<highreso::Sample>,
    contrast: [[u64; 6]; 4],
    answered: bool,
    ready: [bool; 4],
    focused: [bool; 4],
    stopped: [bool; 4],
    anchored: [bool; 4],
    sent: [u64; 4],
    keyframes: [u64; 4],
    keyframe_requests: [u64; 4],
    rates: [Rate; 4],
    transport_failures: u32,
    retention: Retention,
    stage: &'static str,
}

/// The external probe requests this phase only after the existing load
/// measurements and drag checks. No picture data or app identifiers cross
/// the local barrier. Keep the other three tracks live during the wait.
#[derive(Default, serde::Serialize)]
struct Retention {
    #[serde(skip)]
    hold: Option<Instant>,
    #[serde(skip)]
    previous_sent: Option<u64>,
    #[serde(skip)]
    decoded_before_resume: Option<u64>,
    #[serde(skip)]
    hidden: bool,
    #[serde(skip)]
    siblings_before: [u64; 3],
    sibling_presentations: [u64; 3],
    held_sent: Option<u64>,
    held_extra_frames: u64,
    hidden_count: u8,
    restored_count: u8,
    paused_after_ms: u64,
    resumed: bool,
    decoded_after_resume: u64,
}

impl Retention {
    fn sample(&mut self, app: &AppHandle, out: &std::path::Path, sent: u64) -> Result<()> {
        if let Some(before) = self.decoded_before_resume {
            self.decoded_after_resume = RATES.lock().unwrap()[0].decoded.saturating_sub(before);
            if self.decoded_after_resume > 1 && !self.resumed {
                self.resumed = true;
                fs::write(out.join("video.resumed"), b"decoded")?;
            }
        } else if self.hold.is_some() {
            if self.held_sent.is_none() && self.previous_sent == Some(sent) && sent > 0 {
                self.held_sent = Some(sent);
                let rates = RATES.lock().unwrap();
                self.siblings_before = std::array::from_fn(|i| rates[i + 1].presented);
                fs::write(out.join("video.frozen"), b"stable")?;
            }
            self.previous_sent = Some(sent);
            if self.paused_after_ms != 0 && !out.join("resume.point").exists() {
                inspect_resume(app, out)?;
            }
        } else if highreso::current().is_none() && out.join("freeze.request").exists() {
            self.hold = Some(Instant::now());
        }
        Ok(())
    }

    /// Return true only on a visible session after the actual button click.
    fn surface(&mut self, out: &std::path::Path, surface: &WindowSurface, sent: u64) -> Result<bool> {
        let (Some(started), Some(baseline)) = (self.hold, self.held_sent) else {
            return Ok(false);
        };
        self.held_extra_frames = sent.saturating_sub(baseline);
        ensure!(sent == baseline, "frozen source sent another frame");
        let hidden = !surface.visible;
        if self.hidden == hidden {
            return Ok(false);
        }
        self.hidden = hidden;
        if self.hidden {
            if self.restored_count == 2 {
                self.paused_after_ms = started.elapsed().as_millis() as u64;
                ensure!(
                    self.paused_after_ms >= 60_000 && !surface.media_ready,
                    "premature pause"
                );
                let rates = RATES.lock().unwrap();
                self.sibling_presentations =
                    std::array::from_fn(|i| rates[i + 1].presented.saturating_sub(self.siblings_before[i]));
                ensure!(
                    self.sibling_presentations.iter().all(|v| *v > 0),
                    "a sibling stopped during the hold"
                );
                fs::write(out.join("video.paused"), b"paused")?;
            } else {
                self.hidden_count += 1;
                fs::write(out.join(format!("hidden.{}", self.hidden_count)), b"hidden")?;
            }
        } else if self.paused_after_ms != 0 {
            ensure!(out.join("resume.click").exists(), "focus bypassed resume");
            self.hold = None;
            self.decoded_before_resume = Some(RATES.lock().unwrap()[0].decoded);
            return Ok(true);
        } else {
            self.restored_count += 1;
            fs::write(out.join(format!("restored.{}", self.restored_count)), b"visible")?;
        }
        Ok(false)
    }
}

// Observe the actual control in the instrumented viewer. Only a bounded
// client-relative point goes to Win32. The page cannot operate the mouse.
fn inspect_resume(app: &AppHandle, out: &std::path::Path) -> Result<()> {
    let viewer = app
        .get_webview_window("viewer-1")
        .ok_or_else(|| anyhow::anyhow!("viewer gone"))?;
    let directory = out.to_owned();
    mark("resume_probe");
    viewer.eval_with_callback(
        r#"(() => {
          const panel = document.querySelector('.window-viewer__status');
          const button = panel?.querySelector('button');
          const result = (reason, x = 0, y = 0) =>
            [document.visibilityState === 'visible', document.hasFocus(), reason, x, y];
          if (!panel) return result('panel');
          if (!button || button.disabled) return result('button');
          if (button.innerText.trim() !== 'Resume window'
             || panel.querySelector('p')?.innerText.trim() !== 'Window paused') return result('label');
          const r = button.getBoundingClientRect();
          const x = r.x + r.width / 2, y = r.y + r.height / 2;
          if (r.width < 40 || r.height < 12) return result('size');
          if (!button.contains(document.elementFromPoint(x, y))) return result('hit');
          return result('ok', Math.round(x * 10000 / innerWidth), Math.round(y * 10000 / innerHeight));
        })()"#,
        move |raw| {
            // Log only fixed categories. A missing callback, a hidden page,
            // and a rendered button that fails hit testing need different fixes.
            let Ok((visible, focused, reason, x, y)) =
                serde_json::from_str::<(bool, bool, String, u32, u32)>(&raw)
            else {
                return mark("resume_invalid_reply");
            };
            if !visible {
                mark("resume_page_hidden");
            }
            if !focused {
                mark("resume_page_unfocused");
            }
            match reason.as_str() {
                "panel" => return mark("resume_no_panel"),
                "button" => return mark("resume_button_unavailable"),
                "label" => return mark("resume_label_mismatch"),
                "size" => return mark("resume_too_small"),
                "hit" => return mark("resume_hit_failed"),
                "ok" => {}
                _ => return mark("resume_invalid_reply"),
            }
            if !(4000..=6000).contains(&x) || !(3000..=7000).contains(&y) {
                return mark("resume_out_of_range");
            }
            let tmp = directory.join("resume.tmp");
            if fs::write(&tmp, format!("{x} {y}"))
                .and_then(|()| fs::rename(tmp, directory.join("resume.point")))
                .is_err()
            {
                return mark("resume_write_failed");
            }
            mark("resume_point_ready");
        },
    )?;
    Ok(())
}

enum Control {
    Answer(String),
    Stop(usize),
    Surface(WindowSurface),
    Geometry(usize, WindowGeometry),
    Failure,
}

pub(crate) struct Api(UnboundedSender<Control>);
pub(crate) struct Preferences {
    pub(crate) ui_language: UiLanguage,
}

fn invalid() -> ApiError {
    ApiError::InvalidState {
        message: "invalid trial control".into(),
    }
}

impl Api {
    fn post(&self, control: Control) -> Result<(), ApiError> {
        self.0.send(control).map_err(|_| invalid())
    }
    pub(crate) fn ui_preferences(&self) -> Result<Preferences, ApiError> {
        Ok(Preferences {
            ui_language: UiLanguage::English,
        })
    }
    pub(crate) fn open_permission_settings(&self, _: PermissionKind) -> Result<(), ApiError> {
        Err(invalid())
    }
    pub(crate) fn window_share_answer(&self, id: String, answer: String) -> Result<(), ApiError> {
        if id != session(0).id {
            return Err(invalid());
        }
        self.post(Control::Answer(answer))
    }
    pub(crate) fn window_share_viewer_size(&self, id: String, _: ViewerSize) -> Result<(), ApiError> {
        // The prerecorded source is fixed. The renderer follows the actual client area.
        independent_slot(&id).map(|_| ()).ok_or_else(invalid)
    }
    pub(crate) fn window_share_viewer_place(&self, id: String, area: WindowRect, _: bool) -> Result<(), ApiError> {
        independent_slot(&id)
            .filter(|_| area.valid())
            .map(|_| ())
            .ok_or_else(invalid)
    }
    pub(crate) fn window_share_surface(&self, surface: WindowSurface) -> Result<(), ApiError> {
        if !surface.valid() {
            return Err(invalid());
        }
        self.post(Control::Surface(surface))
    }
    pub(crate) fn window_share_stop(&self, id: String) -> Result<(), ApiError> {
        self.post(Control::Stop(independent_slot(&id).ok_or_else(invalid)?))
    }
}

fn session(i: usize) -> WindowSession {
    let rect = WindowRect {
        x: 0.,
        y: 0.,
        width: 1500.,
        height: 940.,
    };
    WindowSession {
        id: format!("af{:022x}{:06x}a{i}", 1_u32, i + 1),
        peer: DeviceId([7; 32]),
        source_window: WindowInfo {
            id: 1 + i as u32,
            pid: 10 + i as i32,
            app_name: format!("MTW-0{}", i + 1),
            title: format!("Card {}", i + 1),
            rect,
        },
        geometry: WindowGeometry {
            rect,
            width: 1500,
            height: 940,
            revision: 1,
            rtp_timestamp: None,
        },
        direction: WindowDirection::Viewer,
        state: WindowState::Ready,
        offer_sdp: None,
        error: None,
        display: false,
        source_display_key: None,
        place: None,
        held: None,
        released: None,
        icon: None,
        minimized: false,
        show_in: None,
        interrupted: false,
    }
}

fn pictures(data: &'static [u8]) -> Vec<&'static [u8]> {
    let mut starts: Vec<usize> = data
        .windows(5)
        .enumerate()
        .filter_map(|(i, chunk)| (chunk == [0, 0, 0, 1, 9]).then_some(i))
        .collect();
    starts.push(data.len());
    starts.windows(2).map(|pair| &data[pair[0] + 6..pair[1]]).collect()
}

pub(crate) fn start(app: &AppHandle) {
    let out = PathBuf::from(std::env::var_os("MELDOW_TRIAL_OUT").expect("test results directory"));
    let (tx, rx) = unbounded_channel();
    app.manage(Arc::new(Api(tx.clone())));
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let mut report = Report::default();
        let result = tokio::time::timeout(Duration::from_secs(640), serve(&app, &out, tx, rx, &mut report)).await;
        let ok = matches!(result, Ok(Ok(())));
        if !ok {
            failure(report.stage, "");
        }
        snapshot(&out, &mut report);
        // Let the caller check the last close while this process still exists.
        tokio::time::sleep(Duration::from_secs(2)).await;
        app.exit(if ok { 0 } else { 1 });
    });
}

fn snapshot(out: &std::path::Path, report: &mut Report) {
    report.diagnostics = DIAG.lock().unwrap().clone();
    #[cfg(windows)]
    {
        use std::sync::atomic::Ordering::Relaxed;
        report.diagnostics.lit_bitmaps = oink_present::TRIAL_LIT.load(Relaxed);
        report.diagnostics.lit_after_paint = oink_present::TRIAL_DC_LIT.load(Relaxed);
        report.contrast = *oink_present::TRIAL_STRIPES.lock().unwrap();
        report.diagnostics.gdi_blits = oink_present::TRIAL_BLITS.load(Relaxed);
        report.diagnostics.gdi_zero_or_error = oink_present::TRIAL_EMPTY_BLITS.load(Relaxed);
    }
    report.periods = highreso::snapshot();
    report.rates = *RATES.lock().unwrap();
    let _ = fs::write(
        out.join("receiver-summary.tmp"),
        serde_json::to_vec_pretty(&report).unwrap(),
    );
    let _ = fs::rename(out.join("receiver-summary.tmp"), out.join("receiver-summary.json"));
}

async fn serve(
    app: &AppHandle,
    out: &std::path::Path,
    tx: UnboundedSender<Control>,
    mut rx: UnboundedReceiver<Control>,
    report: &mut Report,
) -> Result<()> {
    report.stage = "open";
    let cards: [Vec<&[u8]>; 4] = [
        pictures(include_bytes!("card-0.h264")),
        pictures(include_bytes!("card-1.h264")),
        pictures(include_bytes!("card-2.h264")),
        pictures(include_bytes!("card-3.h264")),
    ];
    ensure!(cards.iter().all(|v| v.len() == 60));
    let fail = tx.clone();
    let sender = WindowSender::from_encoded(
        Arc::new(move |slot, geometry| {
            let _ = tx.send(Control::Geometry(slot, geometry));
        }),
        Arc::new(move |_, _| {
            let _ = fail.send(Control::Failure);
        }),
    )
    .await?;
    let mut sessions: [_; 4] = std::array::from_fn(session);
    report.stage = "offer";
    sessions[0].state = WindowState::Connecting;
    sessions[0].offer_sdp = Some(sender.offer().await?);
    crate::viewer::update(app, &sessions[0]);
    report.stage = "waiting_for_answer";
    let mut tick = tokio::time::interval(FRAME);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut sample = tokio::time::interval(Duration::from_secs(2));
    let mut ready = false;
    let startup_deadline = tokio::time::Instant::now() + Duration::from_secs(40);
    let mut index = [0_usize; 4];
    let mut alternate = false;
    let mut hold_tick = 0u8;
    loop {
        tokio::select! {
            _ = sample.tick() => {
                if ready {
                    report.retention.sample(app,out,report.sent[0])?;
                }
                snapshot(out, report);
            },
            _ = FAILED.notified() => anyhow::bail!("trial stage failed"),
            _ = tokio::time::sleep_until(startup_deadline), if !ready => {
                failure("startup_timeout", "");
                anyhow::bail!("no presentation")
            }
            control = rx.recv() => match control {
                Some(Control::Answer(sdp)) => {
                    ensure!(!report.answered);
                    report.stage="answer";
                    sender.answer(sdp).await.inspect_err(|error| failure("apply_answer",&format!("{error:#}")))?;
                    report.answered=true;
                    sessions[0].offer_sdp = None;
                    sessions[0].state = WindowState::Ready;
                    for session in &sessions {
                        crate::viewer::update(app, session);
                    }
                    report.stage="waiting_for_presentation";
                }
                Some(Control::Geometry(i, geometry)) => {
                    if !report.stopped[i] {
                        report.anchored[i]=geometry.rtp_timestamp.is_some();
                        sessions[i].geometry=geometry;
                        crate::viewer::update(app, &sessions[i]);
                    }
                }
                Some(Control::Surface(surface)) => {
                    if let Some(i)=independent_slot(&surface.session_id) {
                        report.ready[i] |= surface.media_ready && surface.visible;
                        if i == 0 && report.retention.hold.is_some() {
                            sender.set_visible(i, surface.visible);
                            if report.retention.surface(out, &surface, report.sent[i])? {
                                index[i] = 0;
                            }
                        }
                        if surface.focused && surface.media_ready {
                            sender.focus(i);
                            report.focused[i]=true;
                        }
                    }
                    if !ready && report.ready.iter().all(|value| *value) {
                        report.stage="desktop";
                        ready=true; highreso::begin(); sender.focus(0);
                        fs::write(out.join("receiver-trial.ready"),b"ready")?;
                    }
                }
                Some(Control::Stop(i)) => {
                    if !report.stopped[i] {
                        report.stopped[i]=true;
                        sender.stop_slot(i);
                    }
                    if !ready {
                        failure("closed_before_ready","");
                        anyhow::bail!("premature viewer close");
                    }
                    if report.stopped.iter().all(|x|*x){ break; }
                }
                Some(Control::Failure) => {
                    // Closing the last viewer may retire its peer connection
                    // just before its queued stop reaches the control loop.
                    if report.stopped.iter().filter(|x|**x).count()<3 {
                        report.transport_failures+=1;
                        anyhow::bail!("trial media error");
                    }
                }
                None => anyhow::bail!("trial control closed"),
            },
            _ = tick.tick(), if report.answered => {
                alternate = !alternate;
                let phase = highreso::current();
                hold_tick = (hold_tick + 1) % 6;
                for i in 0..4 {
                    if report.stopped[i] {continue;}
                    if let Some(stats)=sender.counters(i) {
                        report.sent[i]=stats.sent;
                        report.keyframes[i]=stats.sent_keyframes;
                        if stats.keyframe_requests > report.keyframe_requests[i] {
                            report.keyframe_requests[i]=stats.keyframe_requests;
                            index[i]=0;
                        }
                    }
                    // Read consecutive H.264 pictures at half cadence. Dropping
                    // arbitrary delta frames would invalidate the reference chain.
                    let duration = match phase {
                        _ if report.retention.hold.is_some() && (i == 0 || hold_tick != 0) => continue,
                        _ if report.retention.hold.is_some() => FRAME * 6,
                        Some("idle" | "rest") => continue,
                        Some("one") if i != 0 => continue,
                        Some("balanced") if i != 0 && alternate => continue,
                        Some("balanced") if i != 0 => FRAME * 2,
                        _ => FRAME,
                    };
                    let encoded=EncodedFrame { data:cards[i][index[i]].to_vec(), duration, timestamp:Instant::now(), geometry:session(i).geometry };
                    if let Err(error)=sender.push_encoded(i,encoded) {
                        if report.stopped.iter().filter(|x|**x).count()<3 {return Err(error);}
                    }
                    index[i]=(index[i]+1)%cards[i].len();
                }
            }
        }
    }
    sender.close().await;
    ensure!(ready && report.anchored.iter().all(|v| *v));
    report.stage = "complete";
    Ok(())
}

// This module runs only in the instrumented, synthetic Windows desktop trial.
pub(crate) mod highreso {
    use std::sync::{Mutex, OnceLock};
    use std::time::Instant;

    static PAINT_BASE: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    static REPORTS: Mutex<Vec<Sample>> = Mutex::new(Vec::new());

    pub(crate) fn begin() {
        let _ = EPOCH.set(Instant::now());
    }

    // Let the four pictures settle. Exclude an observation when it straddles
    // a transition. Reuse the normal post-measurement UI probe afterwards.
    fn phase(time: f64) -> Option<&'static str> {
        if time < 0.0 {
            None
        } else if time < 6.0 {
            Some("idle")
        } else if time < 66.0 {
            Some("one")
        } else if time < 126.0 {
            Some("four")
        } else if time < 186.0 {
            Some("balanced")
        } else if time < 192.0 {
            Some("rest")
        } else {
            None
        }
    }

    pub(crate) fn current() -> Option<&'static str> {
        EPOCH.get().and_then(|t| phase(t.elapsed().as_secs_f64()))
    }

    #[derive(Clone, serde::Serialize)]
    pub(super) struct Sample {
        phase: &'static str,
        slot: usize,
        seconds: f64,
        received: u64,
        decoded: u64,
        presented: u64,
        superseded: u64,
        dropped: u64,
        rescaled: u64,
        frame: (u32, u32),
        destination: (u32, u32),
        p95_ms: f64,
        gaps: usize,
        first_packet_to_renderer_ms: f64,
        decode_ms: f64,
        paint_calls: u64,
    }

    pub(super) fn snapshot() -> Vec<Sample> {
        REPORTS.lock().unwrap().clone()
    }

    pub(crate) fn observe(
        label: &str,
        end: Instant,
        seconds: f64,
        received: u64,
        stats: &oink_present::Stats,
        p95_ms: f64,
        gaps: usize,
    ) {
        let Some(slot) = super::slot_from_label(label) else {
            return;
        };
        #[cfg(windows)]
        let count = oink_present::TRIAL_PAINT[slot].load(std::sync::atomic::Ordering::Relaxed);
        #[cfg(not(windows))]
        let count = 0u64;
        let paint_calls = count.saturating_sub(PAINT_BASE[slot].swap(count, std::sync::atomic::Ordering::Relaxed));
        let Some(epoch) = EPOCH.get() else { return };
        let end = end.saturating_duration_since(*epoch).as_secs_f64();
        let Some(stage) = phase(end) else { return };
        if phase(end - seconds) != Some(stage) {
            return;
        }
        REPORTS.lock().unwrap().push(Sample {
            phase: stage,
            paint_calls,
            first_packet_to_renderer_ms: stats.total.mean_ms(stats.presented),
            decode_ms: stats.decode.mean_ms(stats.decoded),
            slot,
            seconds,
            received,
            decoded: stats.decoded,
            presented: stats.presented,
            superseded: stats.superseded,
            dropped: stats.dropped,
            rescaled: stats.scaled,
            frame: stats.picture,
            destination: stats.destination,
            p95_ms,
            gaps,
        });
    }
}
