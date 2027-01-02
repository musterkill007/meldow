"""Throwaway: put the trial into the tests of this disposable checkout."""
from pathlib import Path
import shutil
import sys

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
AGENT = ROOT / "crates/oink-agent"
VIDEO = ROOT / "crates/oink-video"


def swap(path, old, new, needed=True):
    text = path.read_text(encoding="utf-8")
    if text.count(old) != 1:
        if needed:
            raise SystemExit(f"hook in {path.name}: {old!r} {text.count(old)}")
        print(f"not in {path.name}: {old.strip()[:60]!r}")
        return
    path.write_text(text.replace(old, new), encoding="utf-8")


def watch_capture():
    """What comes from the screen. The repaired source gets the same hooks."""
    capture = VIDEO / "native/capture.m"
    swap(capture, "static const uint64_t OinkIdleRepeatUs = 250000;\n",
         "static const uint64_t OinkIdleRepeatUs = 250000;\n" + (HERE / "seen.h").read_text(encoding="utf-8"))
    swap(capture, "        self.independentWindow && empty_window_content(info[SCStreamFrameInfoContentRect]));\n",
         "        self.independentWindow && empty_window_content(info[SCStreamFrameInfoContentRect]));\n"
         "    trial_sample(sample, info, status.integerValue, action, atomic_load(&configuring), self.earliestDisplayTime,\n"
         "        self.geometry, self.displayID);\n")
    swap(capture, "    if (displayTime && displayTime.unsignedLongLongValue < self.earliestDisplayTime) return;\n",
         "    if (displayTime && displayTime.unsignedLongLongValue < self.earliestDisplayTime) {\n"
         "        trial_tell([NSString stringWithFormat:@\"a picture from %llu us before the change is not taken\",\n"
         "            trial_us(self.earliestDisplayTime - displayTime.unsignedLongLongValue)]);\n"
         "        return;\n    }\n")
    swap(capture, "    self.fresh = YES;\n", "    self.fresh = YES;\n    trial_came(displayTime);\n")
    swap(capture, "        if (!repeat) self.freshSlotUs = slot;\n",
         "        if (!repeat) { self.freshSlotUs = slot; trial_went(); }\n")
    swap(capture, "        atomic_fetch_add(&submitted, 1);\n",
         "        atomic_fetch_add(&submitted, 1);\n        trial_goes(self.latest, keyframe, repeat, self.displayID);\n")
    swap(capture, "        [self.stream updateConfiguration:self.configuration completionHandler:^(NSError *failure) {\n",
         "        trial_ask(cursorChanged, showsCursor, current.width != next.width || current.height != next.height, rateChanged);\n"
         "        [self.stream updateConfiguration:self.configuration completionHandler:trial_late(cursorChanged, ^(NSError *failure) {\n"
         "            uint64_t trialApplied = mach_absolute_time();\n")
    end = ("    });\n    if (dispatch_semaphore_wait(done, dispatch_time(DISPATCH_TIME_NOW, 5 * NSEC_PER_SEC)) != 0) {\n")
    swap(capture, "            });\n        }];\n" + end, "            });\n        })];\n" + end)
    swap(capture, "                atomic_store(&self->configuring, false);\n",
         "                atomic_store(&self->configuring, false);\n"
         "                trial_done(trialApplied, failure != nil, cursorChanged, showsCursor);\n")
    swap(capture, "    if ([self prepareEncoderWithLowLatency:YES error:&lowLatencyError]) return YES;\n"
         "    return [self prepareEncoderWithLowLatency:NO error:error];\n",
         "    if ([self prepareEncoderWithLowLatency:YES error:&lowLatencyError]) { trial_tell(@\"a new encoder, low latency\"); return YES; }\n"
         "    BOOL other = [self prepareEncoderWithLowLatency:NO error:error];\n"
         "    trial_tell([NSString stringWithFormat:@\"a new encoder, NOT low latency, usable %d: %@\", other, lowLatencyError]);\n"
         "    return other;\n")


watch_capture()
if "capture" in sys.argv[1:]:
    print("the capture has its hooks")
    raise SystemExit(0)

# Sender and receiver alone.
shutil.copyfile(HERE / "media.rs", VIDEO / "tests/stall.rs")
for name in ("air.rs", "tale.rs"):
    shutil.copyfile(HERE / name, VIDEO / "tests/support" / name)
sender = VIDEO / "src/sender/native.rs"
receiver = VIDEO / "src/receiver/native.rs"
swap(sender, "        let sender = Self::new(SocketAddr::from(([127, 0, 0, 1], 0)), on_geometry, on_error, cursor).await?;\n",
     "        let address = std::env::var(\"TRIAL_ADDRESS\").map_or(std::net::Ipv4Addr::LOCALHOST, |a| a.parse().unwrap());\n"
     "        let sender = Self::new(SocketAddr::from((address, 0)), on_geometry, on_error, cursor).await?;\n")
# What the library does when nobody gives up before it does. The product may do so by itself one day.
swap(sender, "                } else {\n                    self.0.fail(\"window video connection was interrupted\");\n                }\n",
     "                } else if std::env::var_os(\"TRIAL_PATIENT\").is_none() {\n"
     "                    self.0.fail(\"window video connection was interrupted\");\n                }\n", False)
swap(receiver, "            RTCPeerConnectionState::Disconnected | RTCPeerConnectionState::Failed => {\n",
     "            RTCPeerConnectionState::Disconnected if std::env::var_os(\"TRIAL_PATIENT\").is_some() => {}\n"
     "            RTCPeerConnectionState::Disconnected | RTCPeerConnectionState::Failed => {\n", False)
swap(sender, "Ok(false) if last_progress.elapsed() < CURSOR_BACKLOG_TIMEOUT => {},",
     "Ok(false) if last_progress.elapsed() < CURSOR_BACKLOG_TIMEOUT || std::env::var_os(\"TRIAL_PATIENT\").is_some() => {},", False)

# What the packet guard does, and how long a picture waits on its way out.
shutil.copyfile(HERE / "guard.rs", VIDEO / "src/trial_guard.rs")
swap(VIDEO / "src/lib.rs", "mod route;\n", "mod route;\nmod trial_guard;\n")
swap(sender, "        if frames.unreported() >= UNREPORTED_PACKETS {\n",
     "        if crate::trial_guard::holds(frames.unreported(), UNREPORTED_PACKETS) {\n")
swap(sender, "                frames.reported.store(sent, Ordering::Relaxed);\n",
     "                frames.reported.store(sent, Ordering::Relaxed);\n                crate::trial_guard::heard();\n")
swap(sender, "            frames.packets.fetch_add(1, Ordering::Relaxed);\n",
     "            frames.packets.fetch_add(1, Ordering::Relaxed);\n"
     "            let repair = packet.message.has(&Attribute::Retransmission);\n"
     "            crate::trial_guard::left(rtp.header.timestamp, rtp.header.marker, repair);\n")
swap(sender, "            let playout_delay_id = stream.playout_delay_id.load(Ordering::Acquire);\n",
     "            crate::trial_guard::entered();\n"
     "            let playout_delay_id = stream.playout_delay_id.load(Ordering::Acquire);\n")
swap(sender, "                stream.last_timestamp = Some(rtp.header.timestamp);\n",
     "                stream.last_timestamp = Some(rtp.header.timestamp);\n"
     "                crate::trial_guard::named(rtp.header.timestamp);\n")
swap(sender, "struct QueuedFrame {\n", "struct QueuedFrame {\n    since: Instant,\n")
swap(sender, "            state.frames.push_back(QueuedFrame {\n",
     "            state.frames.push_back(QueuedFrame {\n                since: Instant::now(),\n")
swap(sender, "        let frame = queued.frame;\n",
     "        crate::trial_guard::written(queued.since);\n        let frame = queued.frame;\n")
swap(sender, "    frames.restart();\n    loop {\n",
     "    frames.restart();\n    crate::trial_guard::begin();\n    loop {\n")
swap(sender, "        let current = (Instant::now(), counters(&state, &capture, &frames));\n",
     "        crate::trial_guard::second(lock(&frames.state).frames.len(), frames.unreported());\n"
     "        let current = (Instant::now(), counters(&state, &capture, &frames));\n")

# Whole computers.
swap(AGENT / "Cargo.toml", "[target.'cfg(unix)'.dependencies]\nsocket2 = \"0.6\"\n", "[target.'cfg(unix)'.dependencies]\n")
swap(AGENT / "Cargo.toml", "unicode-casefold = \"0.2\"\n", "unicode-casefold = \"0.2\"\nsocket2 = \"0.6\"\n")
swap(AGENT / "src/lib.rs", "mod wallpaper;\n", "mod trial_wire;\nmod wallpaper;\n")
(AGENT / "src/trial_wire.rs").write_text('''//! Throwaway: where the computers of a trial find each other.
use oink_foundation::DeviceId;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Mutex;

static KNOWN: Mutex<Option<HashMap<(DeviceId, DeviceId), SocketAddr>>> = Mutex::new(None);

#[allow(dead_code)]
pub(crate) fn set(own: DeviceId, peer: DeviceId, address: SocketAddr) {
    let mut known = KNOWN.lock().unwrap();
    known.get_or_insert_default().insert((own, peer), address);
}

pub(crate) fn candidates(own: DeviceId, peer: DeviceId, found: Vec<SocketAddr>) -> Vec<SocketAddr> {
    if let Some(address) = KNOWN.lock().unwrap().as_ref().and_then(|known| known.get(&(own, peer))) {
        return vec![*address];
    }
    match std::env::var("TRIAL_PEER_ADDRESS") {
        Ok(address) => vec![address.parse().unwrap()],
        Err(_) => found,
    }
}
''', encoding="utf-8")
swap(AGENT / "src/config_module/runtime.rs",
     "        addresses.retain(|address| seen.insert(*address));\n        addresses\n    }\n    fn sighting(",
     "        addresses.retain(|address| seen.insert(*address));\n"
     "        crate::trial_wire::candidates(self.identity.id(), peer, addresses)\n    }\n    fn sighting(")
swap(AGENT / "src/two_nodes_tests.rs", "mod audio;\nmod computer_use;\n", "mod audio;\nmod computer_use;\nmod stall;\n")
shutil.copyfile(HERE / "stall.rs", AGENT / "src/two_nodes_tests/stall.rs")
(AGENT / "src/two_nodes_tests/stall").mkdir()
for name in ("air.rs", "tale.rs", "session.rs"):
    shutil.copyfile(HERE / name, AGENT / "src/two_nodes_tests/stall" / name)
(AGENT / "src/two_nodes_tests/stall/session").mkdir()
shutil.copyfile(HERE / "windows.rs", AGENT / "src/two_nodes_tests/stall/session/windows.rs")
print("installed")
