//! Throwaway: what macOS answers to a program the person was not asked about yet, beside the product's own wait
//! for it. Usage: net_trial <file to write> <own address> <address to reach>

use oink_video::receiver::{LocalNetworkBlocked, wait_for_local_network};
use std::fs::File;
use std::io::{self, Write};
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

static OUT: OnceLock<Mutex<File>> = OnceLock::new();

/// One line, headed by the time in milliseconds since 1970, which the script knows too.
fn say(text: &str) {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    if let Some(file) = OUT.get()
        && let Ok(mut file) = file.lock()
    {
        // In one piece, because the script reads along.
        let _ = file.write_all(format!("{now} {text}\n").as_bytes());
    }
}

fn told(result: &io::Result<()>) -> String {
    match result {
        Ok(()) => "ok".to_owned(),
        Err(error) => format!("error {} ({:?})", error.raw_os_error().unwrap_or(0), error.kind()),
    }
}

/// The probe of the version before, word for word.
fn old_probe(bind: SocketAddr, mut source: SocketAddr) -> io::Result<()> {
    source.set_port(9);
    let socket = UdpSocket::bind(bind)?;
    socket.connect(source)?;
    socket.send(&[0]).map(drop)
}

/// What the wait of the version before made of it.
fn old_wait_would_end(result: &io::Result<()>) -> bool {
    !result
        .as_ref()
        .is_err_and(|error| error.kind() == io::ErrorKind::HostUnreachable)
}

fn from_a_new_socket(bind: SocketAddr, target: SocketAddr) -> io::Result<()> {
    UdpSocket::bind(bind)?.send_to(&[0], target).map(drop)
}

/// The product's own log lines.
struct Log;

impl tracing::Subscriber for Log {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        metadata.target().starts_with("oink_video") && *metadata.level() <= tracing::Level::INFO
    }

    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        struct Fields(String);
        impl tracing::field::Visit for Fields {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                self.0 += &format!(" {}={value:?}", field.name());
            }
        }
        let mut fields = Fields(String::new());
        event.record(&mut fields);
        say(&format!("the product's log:{}", fields.0));
    }

    fn enter(&self, _: &tracing::span::Id) {}

    fn exit(&self, _: &tracing::span::Id) {}
}

fn main() -> anyhow::Result<()> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let [file, own, target] = arguments.as_slice() else {
        anyhow::bail!("expected a file to write, the own address and the address to reach");
    };
    let _ = OUT.set(Mutex::new(File::create(file)?));
    say(&format!("the program runs from {}", std::env::current_exe()?.display()));
    tracing::subscriber::set_global_default(Log)?;
    let done = trial(own, target);
    if let Err(error) = &done {
        say(&format!("failed: {error:#}"));
    }
    say("== end");
    done
}

fn trial(own: &str, target: &str) -> anyhow::Result<()> {
    let bind = SocketAddr::new(own.parse()?, 0);
    let target = SocketAddr::new(target.parse()?, 9);
    // The first datagram of all goes out as the version before sent it.
    let connected = UdpSocket::bind(bind)?;
    let connect = connected.connect(target);
    say(&format!("a connected socket: connect {}", told(&connect)));
    let sent = connected.send(&[0]).map(drop);
    say(&format!("a connected socket: send {}", told(&sent)));
    let kept = UdpSocket::bind(bind)?;
    let sent = kept.send_to(&[0], target).map(drop);
    say(&format!("a socket that is not connected: send_to {}", told(&sent)));

    let over = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let mut last = String::new();
            while !over.load(Ordering::Relaxed) {
                let old = old_probe(bind, target);
                let now = format!(
                    "now: connected {}, the old wait would {}; not connected {}; not connected since the start {}",
                    told(&old),
                    if old_wait_would_end(&old) { "end" } else { "go on" },
                    told(&from_a_new_socket(bind, target)),
                    told(&kept.send_to(&[0], target).map(drop)),
                );
                if now != last {
                    say(&now);
                    last = now;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        });
        let result = product_wait(target);
        // Long enough to see what the sockets make of the answer.
        std::thread::sleep(Duration::from_millis(1500));
        over.store(true, Ordering::Relaxed);
        result
    })?;
    let sent = connected.send(&[0]).map(drop);
    say(&format!("the connected socket of the start: send {}", told(&sent)));
    Ok(())
}

fn product_wait(target: SocketAddr) -> anyhow::Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let offer = format!(
        "v=0\r\na=candidate:1 1 udp 2130706431 {} 50000 typ host\r\n",
        target.ip()
    );
    say("the product's wait begins");
    let began = Instant::now();
    let result = runtime.block_on(wait_for_local_network(&offer, || say("the product tells the person")));
    let ended = match &result {
        Ok(()) => "the way is free".to_owned(),
        Err(error) if error.is::<LocalNetworkBlocked>() => format!("blocked: {error}"),
        Err(error) => format!("another error: {error:#}"),
    };
    say(&format!(
        "the product's wait ended after {} ms: {ended}",
        began.elapsed().as_millis()
    ));
    Ok(())
}
