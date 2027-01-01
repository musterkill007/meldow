//! Throwaway: the network between two computers that both run on this one. Every packet of both sides
//! goes through it. A door is a socket that stands for the socket of a computer behind it.
use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Weather {
    Clear,
    /// Nothing gets through.
    Still,
    /// Everything waits and arrives in one heap once the weather is clear again.
    Heap,
    /// Every packet has this chance to be lost, and the others take so long each way.
    Poor(f64, Duration),
    /// Nothing gets through but what the computers behind these two doors send.
    Only(u16, u16),
}

struct Packet {
    due: Instant,
    out: Arc<Door>,
    to: SocketAddr,
    data: Vec<u8>,
}

struct Door {
    port: u16,
    behind: SocketAddr,
    socket: Mutex<Option<Arc<UdpSocket>>>,
}

impl Door {
    fn send(&self, to: SocketAddr, data: &[u8]) {
        let socket = lock(&self.socket).clone();
        if let Some(socket) = socket {
            let _ = socket.send_to(data, to);
        }
    }
}

struct State {
    weather: Weather,
    held: Vec<Packet>,
    late: VecDeque<Packet>,
    dice: u64,
    /// So many pictures are still to lose their last packet.
    ends: u32,
}

struct Inner {
    address: Mutex<Ipv4Addr>,
    doors: Mutex<Vec<Arc<Door>>>,
    state: Mutex<State>,
    bell: Condvar,
    passed: AtomicU64,
    lost: AtomicU64,
    /// When the last packet of a picture went through, by the time that the picture has in the video.
    ends: Mutex<HashMap<u32, Instant>>,
}

#[derive(Clone)]
pub(crate) struct Air(Arc<Inner>);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn bind(address: Ipv4Addr, port: u16) -> std::io::Result<UdpSocket> {
    let socket = socket2::Socket::new(
        socket2::Domain::IPV4,
        socket2::Type::DGRAM,
        Some(socket2::Protocol::UDP),
    )?;
    // The network itself must not lose what it should only delay.
    for size in [4_000_000, 1_000_000] {
        if socket.set_recv_buffer_size(size).is_ok() {
            break;
        }
    }
    let _ = socket.set_send_buffer_size(1_000_000);
    socket.bind(&SocketAddr::from((address, port)).into())?;
    let socket = UdpSocket::from(socket);
    socket.set_read_timeout(Some(Duration::from_millis(50)))?;
    Ok(socket)
}

/// Whether this is the last packet of a picture. The head of a packet is not encrypted.
fn ends_picture(data: &[u8]) -> bool {
    data.len() > 12 && data[0] >> 6 == 2 && (96..128).contains(&(data[1] & 0x7f)) && data[1] & 0x80 != 0
}

impl Air {
    pub(crate) fn new(address: Ipv4Addr) -> Self {
        let air = Self(Arc::new(Inner {
            address: Mutex::new(address),
            doors: Mutex::default(),
            state: Mutex::new(State {
                weather: Weather::Clear,
                held: Vec::new(),
                late: VecDeque::new(),
                dice: 0x9e37_79b9_7f4a_7c15,
                ends: 0,
            }),
            bell: Condvar::new(),
            passed: AtomicU64::new(0),
            lost: AtomicU64::new(0),
            ends: Mutex::default(),
        }));
        let courier = air.clone();
        std::thread::spawn(move || courier.deliver());
        air
    }

    /// The door that stands for `behind`. The other computer uses its address.
    pub(crate) fn door(&self, behind: SocketAddr, port: u16) -> SocketAddr {
        let address = *lock(&self.0.address);
        let mut doors = lock(&self.0.doors);
        // Every socket of this machine has a port of its own.
        if let Some(door) = doors.iter().find(|door| door.behind.port() == behind.port()) {
            return SocketAddr::from((address, door.port));
        }
        let socket = bind(address, port).unwrap_or_else(|error| panic!("no door at {address}:{port}: {error}"));
        let here = socket.local_addr().unwrap();
        let door = Arc::new(Door {
            port: here.port(),
            behind,
            socket: Mutex::new(Some(Arc::new(socket))),
        });
        doors.push(Arc::clone(&door));
        drop(doors);
        let air = self.clone();
        std::thread::spawn(move || air.serve(&door));
        here
    }

    fn serve(&self, door: &Door) {
        let mut room = vec![0; 65_536];
        loop {
            let Some(socket) = lock(&door.socket).clone() else {
                std::thread::sleep(Duration::from_millis(5));
                continue;
            };
            match socket.recv_from(&mut room) {
                Ok((length, from)) => {
                    self.door(from, 0);
                    let out = {
                        let doors = lock(&self.0.doors);
                        doors.iter().find(|door| door.behind.port() == from.port()).cloned()
                    };
                    if let Some(out) = out {
                        self.carry(&out, door.behind, &room[..length]);
                    }
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                Err(_) => std::thread::sleep(Duration::from_millis(1)),
            }
        }
    }

    fn carry(&self, out: &Arc<Door>, to: SocketAddr, data: &[u8]) {
        let mut state = lock(&self.0.state);
        if state.ends > 0 && state.weather == Weather::Clear && ends_picture(data) {
            state.ends -= 1;
            self.0.lost.fetch_add(1, Ordering::Relaxed);
            return;
        }
        let now = Instant::now();
        let mut due = now;
        let weather = match state.weather {
            Weather::Only(one, other) if out.port == one || out.port == other => Weather::Clear,
            Weather::Only(..) => Weather::Still,
            weather => weather,
        };
        match weather {
            Weather::Clear if state.late.is_empty() => {
                drop(state);
                self.0.passed.fetch_add(1, Ordering::Relaxed);
                self.stamp(data);
                return out.send(to, data);
            }
            Weather::Clear => {}
            Weather::Still => {
                self.0.lost.fetch_add(1, Ordering::Relaxed);
                return;
            }
            Weather::Heap | Weather::Only(..) => {}
            Weather::Poor(chance, delay) => {
                state.dice ^= state.dice << 13;
                state.dice ^= state.dice >> 7;
                state.dice ^= state.dice << 17;
                if ((state.dice >> 11) as f64) < chance * (1u64 << 53) as f64 {
                    self.0.lost.fetch_add(1, Ordering::Relaxed);
                    return;
                }
                due += delay;
            }
        }
        let packet = |due| Packet {
            due,
            out: Arc::clone(out),
            to,
            data: data.to_vec(),
        };
        if weather == Weather::Heap {
            state.held.push(packet(now));
            return;
        }
        // Nothing overtakes what was sent before.
        let due = state.late.back().map_or(due, |last| last.due.max(due));
        state.late.push_back(packet(due));
        drop(state);
        self.0.bell.notify_one();
    }

    fn deliver(&self) {
        let mut state = lock(&self.0.state);
        loop {
            let now = Instant::now();
            let wait = match state.late.front() {
                Some(packet) if packet.due <= now => {
                    let packet = state.late.pop_front().unwrap();
                    drop(state);
                    self.0.passed.fetch_add(1, Ordering::Relaxed);
                    self.stamp(&packet.data);
                    packet.out.send(packet.to, &packet.data);
                    state = lock(&self.0.state);
                    continue;
                }
                Some(packet) => packet.due - now,
                None => Duration::from_millis(100),
            };
            let waited = self.0.bell.wait_timeout(state, wait);
            state = waited.unwrap_or_else(PoisonError::into_inner).0;
        }
    }

    /// So many of the next pictures lose their last packet.
    #[allow(dead_code, reason = "only one of the trials asks")]
    pub(crate) fn lose_ends(&self, count: u32) {
        lock(&self.0.state).ends = count;
    }

    pub(crate) fn set(&self, weather: Weather) {
        let mut state = lock(&self.0.state);
        state.weather = weather;
        // What has waited comes in at about 200 Mbit/s.
        let mut due = Instant::now();
        for mut packet in std::mem::take(&mut state.held) {
            due += Duration::from_nanos(packet.data.len() as u64 * 40);
            packet.due = due;
            state.late.push_back(packet);
        }
        drop(state);
        self.0.bell.notify_one();
    }

    /// Keeps the time at which the last packet of a picture goes through.
    fn stamp(&self, data: &[u8]) {
        if ends_picture(data) {
            let name = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
            let mut ends = lock(&self.0.ends);
            if ends.len() > 100_000 {
                ends.clear();
            }
            ends.entry(name).or_insert_with(Instant::now);
        }
    }

    /// When the last packet of the picture with this time went through.
    #[allow(dead_code, reason = "only one of the trials asks")]
    pub(crate) fn passed_at(&self, name: u32) -> Option<Instant> {
        lock(&self.0.ends).get(&name).copied()
    }

    /// How many packets got through and how many did not, so far.
    pub(crate) fn counts(&self) -> (u64, u64) {
        (
            self.0.passed.load(Ordering::Relaxed),
            self.0.lost.load(Ordering::Relaxed),
        )
    }

    /// Takes all doors away, as when the address they stand at goes.
    #[allow(dead_code, reason = "only one of the trials changes addresses")]
    pub(crate) fn leave(&self) {
        let doors = lock(&self.0.doors).clone();
        for door in doors {
            let Some(mut socket) = lock(&door.socket).take() else {
                continue;
            };
            // Its thread lets go of it within one timeout.
            while let Err(still) = Arc::try_unwrap(socket) {
                socket = still;
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }

    /// Puts the doors up again, all with the port they had.
    #[allow(dead_code, reason = "only one of the trials changes addresses")]
    pub(crate) fn come(&self, address: Ipv4Addr) {
        *lock(&self.0.address) = address;
        let doors = lock(&self.0.doors).clone();
        for door in doors {
            match bind(address, door.port) {
                Ok(socket) => *lock(&door.socket) = Some(Arc::new(socket)),
                Err(error) => println!("   the door {} did not come back: {error}", door.port),
            }
        }
    }

    /// Puts a door before each socket that this description names, and names the door instead.
    pub(crate) fn front(&self, sdp: &str) -> String {
        let mut lines = String::new();
        for line in sdp.lines().map(str::trim_end) {
            match line.strip_prefix("a=candidate:") {
                Some(rest) => {
                    let mut words: Vec<String> = rest.split_whitespace().map(str::to_owned).collect();
                    let behind = SocketAddr::new(words[4].parse::<IpAddr>().unwrap(), words[5].parse().unwrap());
                    let here = self.door(behind, 0);
                    words[4] = here.ip().to_string();
                    words[5] = here.port().to_string();
                    lines += &format!("a=candidate:{}\r\n", words.join(" "));
                }
                None => {
                    lines += line;
                    lines += "\r\n";
                }
            }
        }
        lines
    }
}
