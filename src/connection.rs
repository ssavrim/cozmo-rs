//! Synchronous UDP transport. Call `poll` regularly to service ACKs and pings.
use crate::{
    Error, Frame, FrameType, Result,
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
const PING_INTERVAL: Duration = Duration::from_millis(500);
const POLL_INTERVAL: Duration = Duration::from_millis(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Listening,
    Connecting,
    Connected,
    Closed,
}

/// No background threads or runtime. A socket only accepts traffic from its peer.
pub struct Connection {
    socket: UdpSocket,
    peer: Option<SocketAddr>,
    server: bool,
    state: State,
    send_window: SendWindow<Packet>,
    receive_window: ReceiveWindow<Packet>,
    received_reliable: bool,
    incoming: VecDeque<Packet>,
    last_retry: Instant,
    last_ping: Instant,
    epoch: Instant,
    ping_counter: u32,
}
impl Connection {
    pub fn connect(address: impl ToSocketAddrs, timeout: Duration) -> Result<Self> {
        Self::connect_cancellable(address, timeout, &mut || false)
    }

    /// Connect, giving up with [`Error::Cancelled`] as soon as `cancelled` returns true.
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
        let mut conn = Self::new(socket, Some(peer), false, State::Connecting)?;
        conn.send_frame(&Frame::reset())?;
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or(Error::Invalid("timeout"))?;
        while conn.state != State::Connected {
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
            incoming: VecDeque::new(),
            last_retry: now,
            last_ping: now,
            epoch: now,
            ping_counter: 0,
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
    pub fn pending(&self) -> usize {
        self.send_window.len()
    }
    pub fn send<M: Message>(&mut self, message: &M) -> Result<()> {
        self.send_packet(message.to_packet()?)
    }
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
            }
            self.send_packets(seq, seq, vec![packet])?;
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
        if now.duration_since(self.last_retry) >= RETRY_INTERVAL {
            for (seq, packet) in self.send_window.iter() {
                self.send_packets(seq, seq, vec![packet.clone()])?;
            }
            self.last_retry = now;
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
    /// `None` means the supplied timeout elapsed. A closed connection returns an error.
    pub fn poll(&mut self, timeout: Duration) -> Result<Option<Packet>> {
        self.tick()?;
        if let Some(packet) = self.incoming.pop_front() {
            return Ok(Some(packet));
        }
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or(Error::Invalid("timeout"))?;
        loop {
            if self.state == State::Closed {
                return Err(Error::Disconnected);
            }
            self.service(Duration::ZERO)?;
            if let Some(packet) = self.incoming.pop_front() {
                return Ok(Some(packet));
            }
            let now = Instant::now();
            if now >= deadline {
                return Ok(None);
            }
            std::thread::sleep(deadline.saturating_duration_since(now).min(POLL_INTERVAL));
        }
    }
    fn service(&mut self, wait: Duration) -> Result<()> {
        self.tick()?;
        if !wait.is_zero() {
            std::thread::sleep(wait);
        }
        let mut bytes = [0; 2048];
        // A finite batch prevents continuous incoming traffic from starving timers.
        for _ in 0..128 {
            let (n, sender) = match self.socket.recv_from(&mut bytes) {
                Ok(value) => value,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(e) => return Err(e.into()),
            };
            if self.peer.is_some_and(|peer| peer != sender) {
                continue;
            }
            let Ok(frame) = Frame::from_bytes(&bytes[..n]) else {
                continue;
            };
            if frame.kind == FrameType::Reset {
                if self.server && self.state == State::Listening {
                    self.peer = Some(sender);
                    self.state = State::Connected;
                    self.send_window.reset();
                    self.receive_window.reset();
                    self.received_reliable = false;
                    self.transmit(protocol::Connect::default().to_packet()?)?;
                }
                // A repeated reset during the handshake simply triggers a Connect resend.
                else if self.server && self.state == State::Connected && !self.received_reliable {
                    self.last_retry = Instant::now() - RETRY_INTERVAL;
                }
                continue;
            }
            if self.peer != Some(sender) {
                continue;
            }
            if frame.kind == FrameType::Fin {
                self.close_local();
                self.incoming
                    .push_back(protocol::Disconnect::default().to_packet()?);
                break;
            }
            if self.state == State::Closed {
                break;
            }
            self.send_window.acknowledge(frame.ack);
            let mut ack_needed = false;
            for packet in frame.packets {
                if packet.is_oob() {
                    self.deliver(packet)?;
                } else {
                    ack_needed = true;
                    self.receive_window.push(packet.seq, packet);
                    while let Some(packet) = self.receive_window.pop() {
                        self.received_reliable = true;
                        self.deliver(packet)?;
                        if self.state == State::Closed {
                            break;
                        }
                    }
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
    fn deliver(&mut self, packet: Packet) -> Result<()> {
        if packet.kind == PacketType::Connect && !self.server {
            self.state = State::Connected;
        }
        if packet.kind == PacketType::Disconnect {
            // The robot must receive no datagrams after Disconnect.
            self.close_local();
        } else if packet.kind == PacketType::Ping && self.server {
            self.send_packets(OOB_SEQ, OOB_SEQ, vec![packet.clone()])?;
        }
        self.incoming.push_back(packet);
        Ok(())
    }
    /// Wait for cumulative acknowledgment of outstanding reliable commands.
    /// Received packets are retained for the next `poll` call.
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
    }
}
impl Drop for Connection {
    fn drop(&mut self) {
        if self.state == State::Connected {
            let _ = self.disconnect(Duration::ZERO);
        }
    }
}
