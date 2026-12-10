//! Synchronous UDP transport. Call `poll` regularly to service ACKs and pings.
//!
//! # Transport policies
//!
//! - **Incoming queue.** Received packets wait in a queue bounded by
//!   [`MAX_INCOMING_PACKETS`] and [`MAX_INCOMING_BYTES`] until [`Connection::poll`]
//!   returns them. When it is full, the oldest out-of-band packet (states, images,
//!   events) is discarded to make room ([`Connection::dropped`] counts them). Reliable
//!   packets are never discarded once acknowledged: while the queue holds no room for
//!   them they stay in the bounded receive window, unacknowledged, and the peer
//!   retransmits them. Acknowledgements carried by incoming frames are applied even
//!   when their packets are discarded, so a flood cannot starve [`Connection::flush`].
//! - **Validation.** Datagrams above [`MAX_RECEIVED_FRAME_SIZE`] are rejected, not
//!   truncated. A client accepts only `Robot` data frames, carrying packets from the
//!   robot (message IDs from `0xb0`, `Connect`, `Disconnect`, `Ping`); a server
//!   accepts only `Engine`, `EngineAct` and `Ping` frames carrying packets for the
//!   robot. A frame that breaks these rules is ignored entirely: nothing in it is
//!   delivered, acknowledged, or taken as an acknowledgement. `ResetAck` frames are
//!   ignored.
//! - **Sends.** [`Connection::send`] returning `Ok` means the packet is committed: a
//!   reliable packet is in the send window and is retransmitted until acknowledged,
//!   even if its first transmission failed. An error means the packet was not queued
//!   and will never be sent, so retrying after an error cannot run a command twice.
//! - **Retransmission.** Incoming datagrams are read before unacknowledged packets
//!   are re-sent. The retransmission interval starts at 100 ms, doubles after each
//!   round without progress up to [`MAX_RETRY_INTERVAL`], and resets when an
//!   acknowledgement makes progress.
//! - **Dead peer.** A client closes the connection when nothing valid has been
//!   received from the robot for the peer timeout ([`DEFAULT_PEER_TIMEOUT`], see
//!   [`Connection::set_peer_timeout`]). A live robot answers the pings sent every
//!   500 ms and streams its state at about 30 Hz, so this silence means it is off, out
//!   of range or rebooted. [`Connection::poll`] then returns a `Disconnect` packet,
//!   then [`Error::Disconnected`].
//! - **Sessions.** A client connection serves one session: once closed, connect
//!   again. A server ([`Connection::listen`]) accepts a new session when a `Reset`
//!   arrives while it is listening or closed, from its current peer after the
//!   handshake (the peer restarted and reset its sequence numbers), or from another
//!   address once the current peer has been silent for the peer timeout. A new
//!   session resets both windows; [`Connection::session`] counts them.
use crate::{
    Error, Frame, FrameType, Result,
    frame::MAX_RECEIVED_FRAME_SIZE,
    protocol::{self, Message, OOB_SEQ, Packet, PacketType, StopAllMotors},
    window::{ReceiveWindow, SendWindow, WINDOW_SIZE},
};
use std::{
    collections::VecDeque,
    net::{SocketAddr, ToSocketAddrs, UdpSocket},
    time::{Duration, Instant},
};

pub const ROBOT_ADDR: &str = "172.31.1.1:5551";
const RETRY_INTERVAL: Duration = Duration::from_millis(100);
/// Upper bound of the retransmission interval after repeated losses.
pub const MAX_RETRY_INTERVAL: Duration = Duration::from_secs(1);
const PING_INTERVAL: Duration = Duration::from_millis(500);
const POLL_INTERVAL: Duration = Duration::from_millis(10);
/// Most packets waiting to be returned by [`Connection::poll`].
pub const MAX_INCOMING_PACKETS: usize = 1024;
/// Most payload bytes waiting to be returned by [`Connection::poll`].
pub const MAX_INCOMING_BYTES: usize = 1 << 20;
/// Silence after which a client considers the robot gone, and after which a server
/// lets a `Reset` from another address replace its peer.
pub const DEFAULT_PEER_TIMEOUT: Duration = Duration::from_secs(10);
/// The robot sends messages with IDs from this value; lower IDs go to the robot.
const FIRST_ROBOT_MESSAGE_ID: u8 = 0xb0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Listening,
    Connecting,
    Connected,
    Closed,
}

/// No background threads or runtime. A socket only accepts traffic from its peer.
/// See the [module documentation](self) for the queue, session and retransmission policies.
pub struct Connection {
    socket: UdpSocket,
    peer: Option<SocketAddr>,
    server: bool,
    state: State,
    send_window: SendWindow<Packet>,
    receive_window: ReceiveWindow<Packet>,
    received_reliable: bool,
    /// The peer sent something other than a `Reset` in this session.
    peer_active: bool,
    incoming: VecDeque<Packet>,
    incoming_bytes: usize,
    incoming_oob: usize,
    incoming_oob_bytes: usize,
    dropped: u64,
    last_retry: Instant,
    retry_interval: Duration,
    retransmit_now: bool,
    last_ping: Instant,
    last_received: Instant,
    peer_timeout: Option<Duration>,
    epoch: Instant,
    ping_counter: u32,
    session: u32,
}
impl Connection {
    pub fn connect(address: impl ToSocketAddrs, timeout: Duration) -> Result<Self> {
        Self::connect_cancellable(address, timeout, &mut || false)
    }

    /// Connect, giving up with [`Error::Cancelled`] as soon as `cancelled` returns true.
    /// A `Fin` or `Disconnect` from the robot during the handshake fails at once with
    /// [`Error::Disconnected`].
    pub fn connect_cancellable(
        address: impl ToSocketAddrs,
        timeout: Duration,
        cancelled: &mut dyn FnMut() -> bool,
    ) -> Result<Self> {
        let peer = address
            .to_socket_addrs()?
            .next()
            .ok_or(Error::Invalid("robot address"))?;
        let socket = UdpSocket::bind(if peer.is_ipv4() {
            "0.0.0.0:0"
        } else {
            "[::]:0"
        })?;
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or(Error::Invalid("timeout"))?;
        let mut conn = Self::new(socket, Some(peer), false, State::Connecting)?;
        conn.send_frame(&Frame::reset())?;
        conn.last_retry = Instant::now();
        while conn.state != State::Connected {
            if conn.state == State::Closed {
                return Err(Error::Disconnected);
            }
            if cancelled() {
                return Err(Error::Cancelled);
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(Error::Timeout);
            }
            // poll puts Connect and any accompanying messages in `incoming`.
            conn.service(deadline.saturating_duration_since(now).min(POLL_INTERVAL))?;
        }
        Ok(conn)
    }
    /// Server mode for simulators, protocol tools and offline integration tests.
    /// It serves successive sessions: see the [module documentation](self).
    pub fn listen(address: impl ToSocketAddrs) -> Result<Self> {
        Self::new(UdpSocket::bind(address)?, None, true, State::Listening)
    }
    fn new(
        socket: UdpSocket,
        peer: Option<SocketAddr>,
        server: bool,
        state: State,
    ) -> Result<Self> {
        socket.set_nonblocking(true)?;
        let now = Instant::now();
        Ok(Self {
            socket,
            peer,
            server,
            state,
            send_window: SendWindow::default(),
            receive_window: ReceiveWindow::default(),
            received_reliable: false,
            peer_active: false,
            incoming: VecDeque::new(),
            incoming_bytes: 0,
            incoming_oob: 0,
            incoming_oob_bytes: 0,
            dropped: 0,
            last_retry: now,
            retry_interval: RETRY_INTERVAL,
            retransmit_now: false,
            last_ping: now,
            last_received: now,
            peer_timeout: Some(DEFAULT_PEER_TIMEOUT),
            epoch: now,
            ping_counter: 0,
            session: 0,
        })
    }
    pub fn state(&self) -> State {
        self.state
    }
    pub fn local_addr(&self) -> Result<SocketAddr> {
        Ok(self.socket.local_addr()?)
    }
    pub fn peer_addr(&self) -> Option<SocketAddr> {
        self.peer
    }
    /// Reliable packets sent and not yet acknowledged.
    pub fn pending(&self) -> usize {
        self.send_window.len()
    }
    /// Received packets waiting to be returned by [`Self::poll`].
    pub fn queued(&self) -> usize {
        self.incoming.len()
    }
    /// Out-of-band packets discarded because the incoming queue was full.
    pub fn dropped(&self) -> u64 {
        self.dropped
    }
    /// Sessions accepted by a server; a client counts none.
    pub fn session(&self) -> u32 {
        self.session
    }
    /// Silence of the peer after which a client closes the connection and a server
    /// accepts a `Reset` from another address. `None` disables both.
    pub fn set_peer_timeout(&mut self, timeout: Option<Duration>) {
        self.peer_timeout = timeout;
    }
    /// Send a message. `Ok` means it is committed: a reliable message is retransmitted
    /// until acknowledged. An error means it was not queued and will never be sent.
    pub fn send<M: Message>(&mut self, message: &M) -> Result<()> {
        self.send_packet(message.to_packet()?)
    }
    /// Send a raw packet, with the guarantees of [`Self::send`].
    pub fn send_packet(&mut self, packet: Packet) -> Result<()> {
        if self.state != State::Connected {
            return Err(Error::Disconnected);
        }
        if packet.kind == PacketType::Disconnect {
            return Err(Error::Invalid("disconnect packet; use disconnect()"));
        }
        self.transmit(packet)
    }
    fn transmit(&mut self, packet: Packet) -> Result<()> {
        if packet.is_oob() {
            self.send_packets(OOB_SEQ, OOB_SEQ, vec![packet])?;
        } else {
            // The last window slot is reserved for StopAllMotors (and Disconnect, which
            // pushes directly): an emergency stop must never find the window full of
            // ordinary commands.
            if packet.id != StopAllMotors::ID && self.send_window.len() >= WINDOW_SIZE - 1 {
                return Err(Error::WindowFull);
            }
            // Validate size before reserving a sequence number.
            self.packet_frame(0, 0, vec![packet.clone()]).to_bytes()?;
            let was_empty = self.send_window.is_empty();
            let seq = self.send_window.push(packet.clone())?;
            if was_empty {
                self.last_retry = Instant::now();
                self.retry_interval = RETRY_INTERVAL;
            }
            // The packet is committed from here: a failed first transmission is a lost
            // datagram that retransmission repairs. Reporting it would invite a caller
            // retry, and the robot would then run the command twice.
            let _ = self.send_packets(seq, seq, vec![packet]);
        }
        Ok(())
    }
    fn ack(&self) -> u16 {
        if self.received_reliable {
            self.receive_window.last_ack()
        } else {
            OOB_SEQ
        }
    }
    fn packet_frame(&self, first_seq: u16, seq: u16, packets: Vec<Packet>) -> Frame {
        Frame {
            kind: if self.server {
                FrameType::Robot
            } else {
                FrameType::Engine
            },
            first_seq,
            seq,
            ack: self.ack(),
            packets,
        }
    }
    fn send_packets(&self, first_seq: u16, seq: u16, packets: Vec<Packet>) -> Result<()> {
        self.send_frame(&self.packet_frame(first_seq, seq, packets))
    }
    fn send_frame(&self, frame: &Frame) -> Result<()> {
        let bytes = frame.to_bytes()?;
        let peer = self.peer.ok_or(Error::Disconnected)?;
        self.socket.send_to(&bytes, peer)?;
        Ok(())
    }
    fn tick(&mut self) -> Result<()> {
        let now = Instant::now();
        if self.state == State::Connecting && now.duration_since(self.last_retry) >= RETRY_INTERVAL
        {
            self.send_frame(&Frame::reset())?;
            self.last_retry = now;
        }
        if self.state != State::Connected {
            return Ok(());
        }
        if !self.server
            && self
                .peer_timeout
                .is_some_and(|timeout| now.duration_since(self.last_received) >= timeout)
        {
            // Dead peer: nothing can reach the robot any more, so stop all traffic.
            self.close_local();
            self.enqueue(protocol::Disconnect::default().to_packet()?);
            return Ok(());
        }
        if self.send_window.is_empty() {
            self.retransmit_now = false;
        } else if self.retransmit_now || now.duration_since(self.last_retry) >= self.retry_interval
        {
            for (seq, packet) in self.send_window.iter() {
                self.send_packets(seq, seq, vec![packet.clone()])?;
            }
            self.last_retry = now;
            if !self.retransmit_now {
                self.retry_interval = (self.retry_interval * 2).min(MAX_RETRY_INTERVAL);
            }
            self.retransmit_now = false;
        }
        if !self.server && now.duration_since(self.last_ping) >= PING_INTERVAL {
            let ping = protocol::Ping {
                time_sent_ms: self.epoch.elapsed().as_secs_f64(),
                counter: self.ping_counter,
                ..Default::default()
            };
            self.send_frame(&Frame {
                kind: FrameType::Ping,
                first_seq: OOB_SEQ,
                seq: OOB_SEQ,
                ack: self.ack(),
                packets: vec![ping.to_packet()?],
            })?;
            self.ping_counter = self.ping_counter.wrapping_add(1);
            self.last_ping = now;
        }
        Ok(())
    }
    /// Receive one packet, servicing retransmissions while waiting.
    /// `None` means the supplied timeout elapsed. Packets received before the
    /// connection closed are still returned; after them, a closed connection returns
    /// an error.
    pub fn poll(&mut self, timeout: Duration) -> Result<Option<Packet>> {
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or(Error::Invalid("timeout"))?;
        loop {
            self.service(Duration::ZERO)?;
            if let Some(packet) = self.dequeue() {
                return Ok(Some(packet));
            }
            if self.state == State::Closed {
                return Err(Error::Disconnected);
            }
            let now = Instant::now();
            if now >= deadline {
                return Ok(None);
            }
            std::thread::sleep(deadline.saturating_duration_since(now).min(POLL_INTERVAL));
        }
    }
    /// Wait, read what has arrived, then service the timers: acknowledgements already
    /// received must not trigger a retransmission.
    fn service(&mut self, wait: Duration) -> Result<()> {
        if !wait.is_zero() {
            std::thread::sleep(wait);
        }
        self.drain_receive_window()?;
        self.receive()?;
        self.tick()
    }
    fn receive(&mut self) -> Result<()> {
        // One more byte than the largest frame detects oversized datagrams, which
        // `recv_from` would otherwise truncate silently.
        let mut bytes = [0; MAX_RECEIVED_FRAME_SIZE + 1];
        // A finite batch prevents continuous incoming traffic from starving timers.
        for _ in 0..128 {
            let (n, sender) = match self.socket.recv_from(&mut bytes) {
                Ok(value) => value,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(e) => return Err(e.into()),
            };
            if n > MAX_RECEIVED_FRAME_SIZE {
                continue;
            }
            let Ok(frame) = Frame::from_bytes(&bytes[..n]) else {
                continue;
            };
            if frame.kind == FrameType::Reset {
                if self.server {
                    self.reset_requested(sender)?;
                }
                continue;
            }
            if self.peer != Some(sender) || self.state == State::Closed {
                continue;
            }
            if frame.kind == FrameType::Fin {
                self.close_local();
                self.enqueue(protocol::Disconnect::default().to_packet()?);
                break;
            }
            if !self.accepts(&frame) {
                continue;
            }
            self.last_received = Instant::now();
            self.peer_active = true;
            if self.send_window.acknowledge(frame.ack) > 0 {
                self.retry_interval = RETRY_INTERVAL;
                self.last_retry = self.last_received;
            }
            let mut ack_needed = false;
            for packet in frame.packets {
                if packet.is_oob() {
                    self.deliver(packet)?;
                } else {
                    ack_needed = true;
                    self.receive_window.push(packet.seq, packet);
                    self.drain_receive_window()?;
                }
                if self.state == State::Closed {
                    break;
                }
            }
            if self.state == State::Closed {
                break;
            }
            if ack_needed {
                self.send_packets(OOB_SEQ, OOB_SEQ, vec![])?;
            }
        }
        Ok(())
    }
    /// Whether a frame from the peer suits this connection's role.
    fn accepts(&self, frame: &Frame) -> bool {
        let kind = if self.server {
            matches!(
                frame.kind,
                FrameType::Engine | FrameType::EngineAct | FrameType::Ping
            )
        } else {
            frame.kind == FrameType::Robot
        };
        kind && frame
            .packets
            .iter()
            .all(|packet| self.accepts_packet(packet))
    }
    /// Whether a packet travels towards this connection's role.
    fn accepts_packet(&self, packet: &Packet) -> bool {
        match packet.kind {
            PacketType::Connect => !self.server,
            PacketType::Disconnect | PacketType::Ping => true,
            PacketType::Keyframe => self.server,
            PacketType::Command | PacketType::Event => {
                packet.id.is_some_and(|id| id >= FIRST_ROBOT_MESSAGE_ID) != self.server
            }
        }
    }
    fn reset_requested(&mut self, sender: SocketAddr) -> Result<()> {
        let same_peer = self.peer == Some(sender);
        match self.state {
            State::Listening | State::Closed => self.start_session(sender),
            // A repeated reset during the handshake simply triggers a Connect resend.
            State::Connected if same_peer && !self.peer_active => {
                self.retransmit_now = true;
                Ok(())
            }
            // The peer restarted on the same address with its sequences reset.
            State::Connected if same_peer => self.start_session(sender),
            State::Connected
                if self
                    .peer_timeout
                    .is_some_and(|timeout| self.last_received.elapsed() >= timeout) =>
            {
                self.start_session(sender)
            }
            _ => Ok(()),
        }
    }
    fn start_session(&mut self, peer: SocketAddr) -> Result<()> {
        self.peer = Some(peer);
        self.state = State::Connected;
        self.send_window.reset();
        self.receive_window.reset();
        self.received_reliable = false;
        self.peer_active = false;
        self.retransmit_now = false;
        self.last_received = Instant::now();
        self.session = self.session.wrapping_add(1);
        self.transmit(protocol::Connect::default().to_packet()?)
    }
    /// Deliver the reliable packets received in order, while the queue has room.
    fn drain_receive_window(&mut self) -> Result<()> {
        while self.state != State::Closed && self.reliable_room() {
            let Some(packet) = self.receive_window.pop() else {
                break;
            };
            self.received_reliable = true;
            self.deliver(packet)?;
        }
        Ok(())
    }
    fn deliver(&mut self, packet: Packet) -> Result<()> {
        if packet.kind == PacketType::Connect && !self.server && self.state == State::Connecting {
            self.state = State::Connected;
        }
        if packet.kind == PacketType::Disconnect {
            // The robot must receive no datagrams after Disconnect.
            self.close_local();
        } else if packet.kind == PacketType::Ping && self.server {
            self.send_packets(OOB_SEQ, OOB_SEQ, vec![packet.clone()])?;
        }
        self.enqueue(packet);
        Ok(())
    }
    /// Whether a reliable packet of any size fits once every out-of-band packet is evicted.
    fn reliable_room(&self) -> bool {
        self.incoming.len() - self.incoming_oob < MAX_INCOMING_PACKETS
            && self.incoming_bytes - self.incoming_oob_bytes + MAX_RECEIVED_FRAME_SIZE
                <= MAX_INCOMING_BYTES
    }
    fn incoming_full(&self, size: usize) -> bool {
        self.incoming.len() >= MAX_INCOMING_PACKETS
            || self.incoming_bytes + size > MAX_INCOMING_BYTES
    }
    /// Queue a received packet, evicting the oldest out-of-band packets when full. A new
    /// out-of-band packet that still does not fit is dropped. Reliable packets reach this
    /// point only when [`Self::reliable_room`] holds, and the `Disconnect` that closes the
    /// connection is always kept.
    fn enqueue(&mut self, packet: Packet) {
        let size = packet.payload.len();
        while self.incoming_full(size) {
            let Some(index) = self.incoming.iter().position(Packet::is_oob) else {
                break;
            };
            if let Some(evicted) = self.incoming.remove(index) {
                self.account(&evicted, false);
                self.dropped += 1;
            }
        }
        if packet.is_oob() && self.incoming_full(size) {
            self.dropped += 1;
            return;
        }
        self.account(&packet, true);
        self.incoming.push_back(packet);
    }
    fn dequeue(&mut self) -> Option<Packet> {
        let packet = self.incoming.pop_front()?;
        self.account(&packet, false);
        Some(packet)
    }
    fn account(&mut self, packet: &Packet, added: bool) {
        let size = packet.payload.len();
        let oob = usize::from(packet.is_oob());
        if added {
            self.incoming_bytes += size;
            self.incoming_oob += oob;
            self.incoming_oob_bytes += oob * size;
        } else {
            self.incoming_bytes -= size;
            self.incoming_oob -= oob;
            self.incoming_oob_bytes -= oob * size;
        }
    }
    /// Wait for cumulative acknowledgment of outstanding reliable commands.
    /// Received packets are retained, within the queue bounds, for the next `poll` call.
    pub fn flush(&mut self, timeout: Duration) -> Result<()> {
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or(Error::Invalid("timeout"))?;
        while !self.send_window.is_empty() {
            if self.state != State::Connected {
                return Err(Error::Disconnected);
            }
            if Instant::now() >= deadline {
                return Err(Error::Timeout);
            }
            self.service(
                deadline
                    .saturating_duration_since(Instant::now())
                    .min(POLL_INTERVAL),
            )?;
        }
        Ok(())
    }
    /// Flush, send Disconnect once, then stop all ping and resend traffic.
    /// Local shutdown also occurs if the flush times out.
    pub fn disconnect(&mut self, timeout: Duration) -> Result<()> {
        if self.state == State::Closed {
            return Ok(());
        }
        if self.state != State::Connected {
            self.close_local();
            return Ok(());
        }
        let flushed = self.flush(timeout);
        let sent = if self.state == State::Connected {
            let packet = protocol::Disconnect::default().to_packet()?;
            let seq = self.send_window.push(packet.clone());
            match seq {
                Ok(seq) => self.send_packets(seq, seq, vec![packet]),
                // Last resort when even the reserved slot is taken: a Fin closing
                // frame is better than silently closing only locally. (A Disconnect
                // packet with an out-of-window sequence would not even parse.)
                Err(Error::WindowFull) => self.send_frame(&Frame {
                    kind: FrameType::Fin,
                    first_seq: OOB_SEQ,
                    seq: OOB_SEQ,
                    ack: self.ack(),
                    packets: vec![],
                }),
                Err(e) => Err(e),
            }
        } else {
            Ok(())
        };
        self.close_local();
        flushed.and(sent)
    }
    fn close_local(&mut self) {
        self.state = State::Closed;
        self.send_window.reset();
        self.receive_window.reset();
        self.retransmit_now = false;
    }
}
impl Drop for Connection {
    fn drop(&mut self) {
        if self.state == State::Connected {
            let _ = self.disconnect(Duration::ZERO);
        }
    }
}
