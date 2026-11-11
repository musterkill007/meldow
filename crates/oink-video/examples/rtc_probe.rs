//! Browser interoperability probe using an encoded fixture or a live extended display.
//! Usage: cargo run -p oink-video --features test-support --example rtc_probe -- file.h264
//! Or create an extended display (optionally moving one window onto it) and stream it:
//! rtc_probe --display [--window-id 123] [--size 1600x900]
//! `POST resize?w=W&h=H&scale=S` then behaves like a viewer reporting its size.
//! Or capture an existing display without creating one (capture/encode rates only):
//! rtc_probe --display-id 1 [--encode 1920x1080]
//! A fixture plays at `--fps` (default 60). `GET status` reports cumulative
//! pipeline counts; the page reports frames it actually presented per window.
//! A fixture must be 1280x720/30 H.264 constrained baseline with AUDs and repeated
//! SPS/PPS on IDRs. The listener binds only to loopback and uses a random path.

#[cfg(not(target_os = "macos"))]
fn main() -> anyhow::Result<()> {
    anyhow::bail!("run this sender probe on macOS")
}

#[cfg(target_os = "macos")]
fn main() -> anyhow::Result<()> {
    let run = || {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()?
            .block_on(probe::run())
    };
    if matches!(std::env::args().nth(1).as_deref(), Some("--display" | "--display-id")) {
        appkit_host::run(run)
    } else {
        run()
    }
}

#[cfg(target_os = "macos")]
mod appkit_host {
    use std::ffi::c_void;

    #[link(name = "AppKit", kind = "framework")]
    unsafe extern "C" {
        fn NSApplicationLoad() -> bool;
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFRunLoopDefaultMode: *const c_void;
        static kCFRunLoopCommonModes: *const c_void;
        fn CFRunLoopRunInMode(mode: *const c_void, seconds: f64, return_after_source: u8) -> i32;
        fn CFRunLoopGetMain() -> *mut c_void;
        fn CFAbsoluteTimeGetCurrent() -> f64;
        fn CFRunLoopTimerCreate(
            allocator: *const c_void,
            fire_date: f64,
            interval: f64,
            flags: usize,
            order: isize,
            callout: extern "C" fn(*mut c_void, *mut c_void),
            context: *mut c_void,
        ) -> *mut c_void;
        fn CFRunLoopAddTimer(run_loop: *mut c_void, timer: *mut c_void, mode: *const c_void);
    }

    extern "C" fn keep_alive(_timer: *mut c_void, _info: *mut c_void) {}
    #[link(name = "objc")]
    unsafe extern "C" {
        fn objc_autoreleasePoolPush() -> *mut c_void;
        fn objc_autoreleasePoolPop(pool: *mut c_void);
    }

    struct Pool(*mut c_void);
    impl Pool {
        fn new() -> Self {
            // SAFETY: The pool is pushed and popped on this same main thread.
            Self(unsafe { objc_autoreleasePoolPush() })
        }
    }
    impl Drop for Pool {
        fn drop(&mut self) {
            // SAFETY: This unique guard consumes its thread-local pool exactly once.
            unsafe { objc_autoreleasePoolPop(self.0) };
        }
    }

    /// ScreenCaptureKit needs an initialized Cocoa/WindowServer session. A plain
    /// Tokio CLI does not provide one; the product backend already has an AppKit
    /// main thread. Keep native initialization and run-loop servicing here, while
    /// the probe's blocking capture preparation remains on its worker runtime.
    pub fn run(work: impl FnOnce() -> anyhow::Result<()> + Send + 'static) -> anyhow::Result<()> {
        let _outer_pool = Pool::new();
        anyhow::ensure!(
            // SAFETY: Rust main calls this before creating workers. NSApplicationLoad
            // is the public AppKit initializer for non-Cocoa entry points and is idempotent.
            unsafe { NSApplicationLoad() },
            "could not initialize the AppKit capture host"
        );
        // A run loop without sources returns immediately and never drains the
        // main dispatch queue, which extended-display configuration relies on.
        // SAFETY: Main-thread CoreFoundation calls; the timer lives for the process.
        unsafe {
            let timer = CFRunLoopTimerCreate(
                std::ptr::null(),
                CFAbsoluteTimeGetCurrent() + 1.0,
                1.0,
                0,
                0,
                keep_alive,
                std::ptr::null_mut(),
            );
            CFRunLoopAddTimer(CFRunLoopGetMain(), timer, kCFRunLoopCommonModes);
        }
        let worker = std::thread::Builder::new()
            .name("oink-video-probe".into())
            .spawn(work)?;
        while !worker.is_finished() {
            let _pool = Pool::new();
            // SAFETY: The exported mode is a process-lifetime CFString; this runs
            // only the main thread's default mode, in bounded 100 ms intervals.
            let result = unsafe { CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.1, 0) };
            if result == 1 {
                // kCFRunLoopRunFinished: no installed sources yet; avoid spinning.
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }
        match worker.join() {
            Ok(result) => result,
            Err(panic) => std::panic::resume_unwind(panic),
        }
    }
}

#[cfg(target_os = "macos")]
mod probe {
    use anyhow::{Context, Result, bail, ensure};
    use oink_foundation::window_share::{
        DEFAULT_SCREEN_POINTS, MAX_SDP_BYTES, ViewerSize, WindowGeometry, WindowInfo, WindowRect, encode_size,
        screen_points,
    };
    use oink_video::{
        Sender,
        capture::{self, EncodedFrame},
    };
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::sync::watch;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CgRect {
        x: f64,
        y: f64,
        width: f64,
        height: f64,
    }
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGDisplayBounds(display: u32) -> CgRect;
    }
    const MAX_FIXTURE_BYTES: u64 = 32 * 1024 * 1024;

    /// The live extended display, its geometry revision and an optionally moved window.
    struct Extended {
        display: capture::VirtualDisplay,
        revision: Mutex<u64>,
        moved: Option<(WindowInfo, WindowRect)>,
    }

    struct App {
        sender: Sender,
        /// Monotonic origin for `status` readings.
        started: Instant,
        extended: Option<Arc<Extended>>,
        token: String,
        origin: String,
        status: Arc<Mutex<String>>,
        geometry: Arc<Mutex<Option<WindowGeometry>>>,
        stop: watch::Sender<bool>,
    }

    pub async fn run() -> Result<()> {
        let mut args = std::env::args().skip(1);
        let source = args.next().context("provide an H.264 fixture path or --display")?;
        let status = Arc::new(Mutex::new("等待连接".to_owned()));
        let errors = Arc::clone(&status);
        let geometry = Arc::new(Mutex::new(None));
        let updates = Arc::clone(&geometry);
        let on_geometry: Arc<dyn Fn(WindowGeometry) + Send + Sync> =
            Arc::new(move |value| *updates.lock().unwrap() = Some(value));
        let on_error: Arc<dyn Fn(String) + Send + Sync> = Arc::new(move |error| *errors.lock().unwrap() = error);
        let (sender, fixture, extended) = if source == "--display-id" {
            let display: u32 = args.next().context("--display-id requires a display id")?.parse()?;
            let mut encode = None;
            while let Some(flag) = args.next() {
                let value = args.next().with_context(|| format!("{flag} requires a value"))?;
                match flag.as_str() {
                    "--encode" => {
                        let (w, h) = value.split_once('x').context("--encode expects WxH")?;
                        encode = Some((w.parse()?, h.parse()?));
                    }
                    _ => bail!("unknown option {flag}"),
                }
            }
            // SAFETY: A plain CoreGraphics query by display id.
            let bounds = unsafe { CGDisplayBounds(display) };
            let rect = WindowRect {
                x: bounds.x,
                y: bounds.y,
                width: bounds.width,
                height: bounds.height,
            };
            ensure!(rect.valid(), "display {display} is not online");
            let (width, height) = encode.unwrap_or_else(|| encode_size((rect.width as u32, rect.height as u32), None));
            let geometry = WindowGeometry {
                revision: 1,
                rtp_timestamp: None,
                rect,
                width,
                height,
            };
            eprintln!("capturing existing display {display} at {rect:?}, encoding {width}x{height}");
            let sender = Sender::start(
                display,
                geometry,
                std::net::SocketAddr::from(([127, 0, 0, 1], 9)),
                on_geometry,
                on_error,
            )
            .await?;
            (sender, None, None)
        } else if source == "--display" {
            let (mut window_id, mut points) = (None, DEFAULT_SCREEN_POINTS);
            while let Some(flag) = args.next() {
                let value = args.next().with_context(|| format!("{flag} requires a value"))?;
                match flag.as_str() {
                    "--window-id" => window_id = Some(value.parse::<u32>()?),
                    "--size" => {
                        let (w, h) = value.split_once('x').context("--size expects WxH")?;
                        points = (w.parse()?, h.parse()?);
                    }
                    _ => bail!("unknown option {flag}"),
                }
            }
            let (extended, geometry) = tokio::task::spawn_blocking(move || -> Result<_> {
                let display = capture::VirtualDisplay::create(0x0b0e, points)?;
                let rect = display.bounds().context("extended display has no bounds")?;
                let moved = match window_id {
                    Some(id) => {
                        let window = capture::windows()?
                            .into_iter()
                            .find(|window| window.id == id)
                            .context("selected window is unavailable")?;
                        let original = capture::move_window_to_display(&window, rect)?;
                        Some((window, original))
                    }
                    None => None,
                };
                let (width, height) = encode_size(points, None);
                let geometry = WindowGeometry {
                    revision: 1,
                    rtp_timestamp: None,
                    rect,
                    width,
                    height,
                };
                eprintln!(
                    "extended display {} at {rect:?}, encoding {width}x{height}",
                    display.id()
                );
                Ok((
                    Arc::new(Extended {
                        display,
                        revision: Mutex::new(1),
                        moved,
                    }),
                    geometry,
                ))
            })
            .await??;
            let sender = Sender::start(
                extended.display.id(),
                geometry,
                std::net::SocketAddr::from(([127, 0, 0, 1], 9)),
                on_geometry,
                on_error,
            )
            .await?;
            (sender, None, Some(extended))
        } else {
            ensure!(
                std::fs::metadata(&source)?.len() <= MAX_FIXTURE_BYTES,
                "fixture exceeds 32 MiB"
            );
            let units = access_units(&std::fs::read(source)?)?;
            let mut fps = 60u32;
            while let Some(flag) = args.next() {
                let value = args.next().with_context(|| format!("{flag} requires a value"))?;
                match flag.as_str() {
                    "--fps" => fps = value.parse()?,
                    _ => bail!("unknown option {flag}"),
                }
            }
            ensure!((1..=240).contains(&fps), "--fps must be between 1 and 240");
            let (sender, input) = Sender::from_encoded(on_geometry, on_error).await?;
            (sender, Some((input, units, Duration::from_secs(1) / fps)), None)
        };
        let (stop, mut stopping) = watch::channel(false);
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let origin = format!("http://{}", listener.local_addr()?);
        let mut random = [0_u8; 16];
        getrandom::fill(&mut random).map_err(|error| anyhow::anyhow!("cannot create probe token: {error}"))?;
        let token: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
        let app = Arc::new(App {
            sender,
            started: Instant::now(),
            extended,
            token,
            origin,
            status,
            geometry,
            stop,
        });
        println!("{}/{}/", app.origin, app.token);

        let mut feed_stop = app.stop.subscribe();
        let feed = tokio::spawn(async move {
            let Some((input, units, period)) = fixture else {
                return;
            };
            let mut ticker = tokio::time::interval(period);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut index = 0;
            loop {
                tokio::select! {
                    _ = feed_stop.changed() => break,
                    _ = ticker.tick() => {
                        let frame = EncodedFrame {
                            data: units[index].clone(), duration: period, timestamp: Instant::now(),
                            geometry: WindowGeometry {
                                revision: 1,
                                rect: WindowRect { x: 0., y: 0., width: 1280., height: 720. },
                                width: 1280, height: 720,
                                rtp_timestamp: None,
                            },
                        };
                        if input.push(frame).is_err() { break; }
                        index = (index + 1) % units.len();
                    }
                }
            }
        });
        loop {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => break,
                _ = stopping.changed() => break,
                client = listener.accept() => {
                    let (client, _) = client?;
                    let app = Arc::clone(&app);
                    tokio::spawn(async move {
                        let _ = tokio::time::timeout(Duration::from_secs(15), handle(client, app)).await;
                    });
                }
            }
        }
        app.stop.send_replace(true);
        let _ = feed.await;
        app.sender.close().await;
        if let Some(extended) = app.extended.clone() {
            tokio::task::spawn_blocking(move || {
                if let Some((window, frame)) = &extended.moved {
                    capture::restore_window(window, *frame);
                }
            })
            .await?;
        }
        Ok(())
    }

    fn access_units(data: &[u8]) -> Result<Vec<Vec<u8>>> {
        let mut boundaries = Vec::new();
        let mut index = 0;
        while index + 4 < data.len() {
            let prefix = if data[index..].starts_with(&[0, 0, 0, 1]) {
                4
            } else if data[index..].starts_with(&[0, 0, 1]) {
                3
            } else {
                index += 1;
                continue;
            };
            if data[index + prefix] & 0x1f == 9 {
                boundaries.push(index);
            }
            index += prefix + 1;
        }
        ensure!(
            !boundaries.is_empty(),
            "H.264 fixture needs access-unit delimiters (aud=1)"
        );
        ensure!(boundaries[0] == 0, "fixture must start with an access-unit delimiter");
        boundaries.push(data.len());
        Ok(boundaries
            .windows(2)
            .map(|pair| data[pair[0]..pair[1]].to_vec())
            .collect())
    }

    async fn handle(mut stream: TcpStream, app: Arc<App>) -> Result<()> {
        let request = read_request(&mut stream).await?;
        let base = format!("/{}/", app.token);
        let Some(path) = request.path.strip_prefix(&base) else {
            return respond(&mut stream, 404, "text/plain", "Not found").await;
        };
        if request.method == "POST" && request.origin.as_deref() != Some(app.origin.as_str()) {
            return respond(&mut stream, 403, "text/plain", "Invalid origin").await;
        }
        let outcome: Result<(u16, &str, String)> = match (request.method.as_str(), path) {
            ("GET", "") => Ok((200, "text/html; charset=utf-8", PAGE.to_owned())),
            ("GET", "offer") => app.sender.offer().await.map(|sdp| (200, "text/plain", sdp)),
            ("POST", "answer") => match String::from_utf8(request.body) {
                Ok(sdp) => app.sender.answer(sdp).await.map(|_| (200, "text/plain", "OK".into())),
                Err(error) => Err(error.into()),
            },
            ("POST", path) if path.starts_with("resize?") => resize(&app, &path["resize?".len()..]).await,
            ("GET", "status") => Ok((200, "application/json", {
                let c = app.sender.counters();
                serde_json::json!({
                    "status": app.status.lock().unwrap().clone(),
                    "geometry": *app.geometry.lock().unwrap(),
                    "monotonic_ms": app.started.elapsed().as_secs_f64() * 1000.0,
                    "counters": {
                        "screen_frames": c.capture.screen_frames, "submitted": c.capture.submitted,
                        "repeated": c.capture.repeated, "encoded": c.capture.encoded,
                        "encoder_dropped": c.capture.encoder_dropped, "encoder_busy": c.capture.encoder_busy,
                        "sps_level": c.capture.sps_level, "queued": c.queued, "skipped": c.skipped, "sent": c.sent,
                            "negotiated_level": c.negotiated_level,
                    },
                })
                .to_string()
            })),
            ("POST", "stop") => {
                respond(&mut stream, 200, "text/plain", "OK").await?;
                app.stop.send_replace(true);
                return Ok(());
            }
            _ => Ok((404, "text/plain", "Not found".to_owned())),
        };
        match outcome {
            Ok((status, content_type, body)) => respond(&mut stream, status, content_type, &body).await,
            Err(error) => respond(&mut stream, 400, "text/plain; charset=utf-8", &error.to_string()).await,
        }
    }

    /// Simulates the viewer reporting its picture size in physical pixels and scale.
    async fn resize(app: &Arc<App>, query: &str) -> Result<(u16, &'static str, String)> {
        let extended = app.extended.clone().context("resize needs --display")?;
        let value = |name: &str| {
            query
                .split('&')
                .find_map(|pair| pair.strip_prefix(name).and_then(|rest| rest.strip_prefix('=')))
                .map(str::to_owned)
        };
        let viewer = ViewerSize {
            width: value("w").context("missing w")?.parse()?,
            height: value("h").context("missing h")?.parse()?,
            scale: value("scale").map_or(Ok(1.0), |s| s.parse())?,
        };
        ensure!(viewer.valid(), "invalid viewer size");
        let points = screen_points(viewer);
        let display = Arc::clone(&extended);
        let rect = tokio::task::spawn_blocking(move || -> Result<WindowRect> {
            display.display.resize(points)?;
            display.display.bounds().context("extended display has no bounds")
        })
        .await??;
        let (width, height) = encode_size(points, Some(viewer));
        let revision = {
            let mut revision = extended.revision.lock().unwrap();
            *revision += 1;
            *revision
        };
        app.sender.resize(WindowGeometry {
            revision,
            rtp_timestamp: None,
            rect,
            width,
            height,
        })?;
        Ok((
            200,
            "application/json",
            serde_json::json!({ "points": points, "encode": [width, height], "rect": rect, "revision": revision })
                .to_string(),
        ))
    }

    struct Request {
        method: String,
        path: String,
        origin: Option<String>,
        body: Vec<u8>,
    }

    async fn read_request(stream: &mut TcpStream) -> Result<Request> {
        let mut bytes = Vec::new();
        let end = loop {
            let mut chunk = [0_u8; 2048];
            let count = stream.read(&mut chunk).await?;
            ensure!(count != 0, "connection ended before request headers");
            bytes.extend_from_slice(&chunk[..count]);
            if let Some(end) = bytes.windows(4).position(|part| part == b"\r\n\r\n") {
                ensure!(end <= 8192, "request headers too large");
                break end + 4;
            }
            ensure!(bytes.len() <= 8192, "request headers too large");
        };
        let header = std::str::from_utf8(&bytes[..end])?;
        let mut lines = header.split("\r\n");
        let mut first = lines.next().context("missing request line")?.split_whitespace();
        let method = first.next().context("missing method")?.to_owned();
        let path = first.next().context("missing path")?.to_owned();
        let mut length = None;
        let mut origin = None;
        for line in lines.filter(|line| !line.is_empty()) {
            let (name, value) = line.split_once(':').context("invalid header")?;
            if name.eq_ignore_ascii_case("content-length") {
                ensure!(length.is_none(), "duplicate content length");
                length = Some(value.trim().parse::<usize>()?);
            } else if name.eq_ignore_ascii_case("origin") {
                ensure!(origin.is_none(), "duplicate origin");
                origin = Some(value.trim().to_owned());
            } else if name.eq_ignore_ascii_case("transfer-encoding") {
                bail!("transfer encoding is unsupported");
            }
        }
        let length = length.unwrap_or(0);
        ensure!(length <= MAX_SDP_BYTES, "request body too large");
        let mut body = bytes[end..].to_vec();
        ensure!(body.len() <= length, "unexpected request body");
        let remaining = length - body.len();
        let previous = body.len();
        body.resize(length, 0);
        if remaining > 0 {
            stream.read_exact(&mut body[previous..]).await?;
        }
        Ok(Request {
            method,
            path,
            origin,
            body,
        })
    }

    async fn respond(stream: &mut TcpStream, status: u16, content_type: &str, body: &str) -> Result<()> {
        let headers = format!(
            "HTTP/1.1 {status} Response\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\nX-Content-Type-Options: nosniff\r\n\r\n",
            body.len()
        );
        stream.write_all(headers.as_bytes()).await?;
        stream.write_all(body.as_bytes()).await?;
        stream.shutdown().await?;
        Ok(())
    }

    const PAGE: &str = r#"<!doctype html><html lang="zh-CN"><meta charset="utf-8"><title>Oink 视频连接</title>
<style>body{margin:32px;font:16px system-ui;background:#171819;color:#fff}video{display:block;width:min(100%,1280px);background:#000;margin-top:20px}button{padding:10px 20px;margin-right:8px}output{display:block;margin:14px 0}</style>
<h1>Oink 视频连接</h1><button id="connect">连接视频</button><button id="stop">停止</button><output id="state">等待连接</output><output id="frames">已显示 0 帧</output><output id="rtp">RTP 尚未呈现</output><output id="anchor">等待源帧</output><output id="rate">实际呈现：等待第一帧</output><video id="video" autoplay playsinline muted></video>
<script>
const state=document.querySelector('#state'), video=document.querySelector('#video'), frames=document.querySelector('#frames');
let pc, count=0;
async function request(path,options){const response=await fetch(path,options);const body=await response.text();if(!response.ok)throw Error(body);return body;}
document.querySelector('#connect').onclick=async()=>{try{
 document.querySelector('#connect').disabled=true;state.textContent='正在连接';
 pc=new RTCPeerConnection({iceServers:[]});pc.onconnectionstatechange=()=>state.textContent=pc.connectionState;
 pc.ontrack=event=>{video.srcObject=event.streams[0]||new MediaStream([event.track]);video.play().catch(error=>state.textContent=error.message);};
 await pc.setRemoteDescription({type:'offer',sdp:await request('offer')});
 await pc.setLocalDescription(await pc.createAnswer());
 if(pc.iceGatheringState!=='complete')await new Promise((resolve,reject)=>{const timer=setTimeout(()=>reject(Error('ICE 超时')),10000);pc.addEventListener('icegatheringstatechange',()=>{if(pc.iceGatheringState==='complete'){clearTimeout(timer);resolve();}});});
 await request('answer',{method:'POST',body:pc.localDescription.sdp});
}catch(error){state.textContent=error.message;pc?.close();}};
let rateBase=null,lastPresented=0;
function painted(now,metadata){count++;lastPresented=metadata.presentedFrames??count;rateBase??={at:now,presented:lastPresented};frames.textContent=`已显示 ${count} 帧 · ${video.videoWidth} × ${video.videoHeight}`;document.querySelector('#rtp').textContent=`RTP ${metadata.rtpTimestamp}`;video.requestVideoFrameCallback(painted);}
video.requestVideoFrameCallback(painted);
// Frames actually presented per 5 s window (presentedFrames difference over the page clock).
setInterval(()=>{if(!rateBase)return;const at=performance.now(),frames=lastPresented-rateBase.presented,ms=at-rateBase.at;window.__oinkRate={window_ms:ms,presented_frames:frames,fps:frames*1000/ms,width:video.videoWidth,height:video.videoHeight};document.querySelector('#rate').textContent=`实际呈现 ${(frames*1000/ms).toFixed(1)} fps（${frames} 帧 / ${(ms/1000).toFixed(2)} s，${video.videoWidth}×${video.videoHeight}）`;rateBase={at,presented:lastPresented};},5000);
const polling=setInterval(async()=>{try{const value=JSON.parse(await request('status'));if(value.geometry)document.querySelector('#anchor').textContent=`源帧 ${value.geometry.rtp_timestamp} · 几何 ${value.geometry.revision}`;}catch{}},500);
document.querySelector('#stop').onclick=async()=>{clearInterval(polling);pc?.close();video.srcObject=null;state.textContent='已停止';await request('stop',{method:'POST'});};
</script></html>"#;
}
