//! Unified GameShare streaming session engine shared by Linux native Wi-Fi sockets
//! and ESP32/FX2LP smoltcp bridge links. All logs are structured English via `tracing`.
use crate::{net::Network, radio::Radio, wire};
use anyhow::{Context, Result, bail, ensure};
use deckshare_core::{
    cancel,
    feedback::{self, Controls, VirtualStyle},
    flat,
    ldn::{self, Host, Keys},
    lrp::{self, ControlDecoder, MatchingInfo},
    lsp::{self, MediaUnit},
    quality,
};
use deckshare_media::{diagnose, pcap};
use std::{
    collections::VecDeque,
    io::{self, Read, Write},
    net::{Ipv4Addr, TcpStream, UdpSocket},
    os::fd::OwnedFd,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::SyncSender,
    },
    time::{Duration, Instant},
};

#[derive(Clone, Debug)]
pub enum RoomProfileEvent {
    MembersDiscovered { member_refs: Vec<[u8; 16]> },
    UserProfile(lrp::DecodedUserProfile),
    GameInfo(lrp::DecodedGameInfo),
}

pub struct Hooks {
    pub video: SyncSender<MediaUnit>,
    pub audio: Option<SyncSender<MediaUnit>>,
    pub controls: Arc<Mutex<Vec<Controls>>>,
    pub stop: Arc<AtomicBool>,
    pub profile_events: Option<SyncSender<RoomProfileEvent>>,
}

pub trait Transport {
    type Handle: Copy;
    fn connected(&self) -> bool;
    fn requires_session_reply(&self) -> bool {
        false
    }
    fn poll(&mut self, now: smoltcp::time::Instant) -> Result<Vec<u8>>;
    fn send(&mut self, data: &[u8]) -> Result<usize>;
    fn open_udp(&mut self, port: u16) -> Result<Self::Handle>;
    fn receive_udp(&mut self, handle: Self::Handle) -> Result<Vec<Vec<u8>>>;
    fn send_udp(
        &mut self,
        handle: Self::Handle,
        data: &[u8],
        host: [u8; 4],
        port: u16,
    ) -> Result<bool>;
}

impl Transport for Network {
    type Handle = smoltcp::iface::SocketHandle;
    fn connected(&self) -> bool {
        self.connected
    }
    fn poll(&mut self, time: smoltcp::time::Instant) -> Result<Vec<u8>> {
        self.poll(time)
    }
    fn send(&mut self, data: &[u8]) -> Result<usize> {
        self.send(data)
    }
    fn open_udp(&mut self, port: u16) -> Result<Self::Handle> {
        self.open_udp(port)
    }
    fn receive_udp(&mut self, h: Self::Handle) -> Result<Vec<Vec<u8>>> {
        self.receive_udp(h)
    }
    fn send_udp(&mut self, h: Self::Handle, data: &[u8], host: [u8; 4], port: u16) -> Result<bool> {
        self.send_udp(h, data, host, port)
    }
}

/// Linux native sockets handed off from `deckshare-wifi-helper` via SCM_RIGHTS.
pub struct NativeSockets {
    tcp: TcpStream,
    udp: [UdpSocket; 3],
    pub peer: Ipv4Addr,
}

impl NativeSockets {
    pub fn from_owned_fds(fds: [OwnedFd; 4]) -> Result<Self> {
        let [a, b, c, d] = fds;
        let tcp = TcpStream::from(a);
        let udp = [UdpSocket::from(b), UdpSocket::from(c), UdpSocket::from(d)];
        let std::net::IpAddr::V4(peer) = tcp.peer_addr()?.ip() else {
            bail!("expected IPv4 peer endpoint");
        };
        let std::net::IpAddr::V4(local) = tcp.local_addr()?.ip() else {
            bail!("expected IPv4 local endpoint");
        };
        ensure!(
            (peer.is_link_local() && local.is_link_local() && local != peer)
                || (peer.is_loopback() && local.is_loopback()),
            "expected link-local or loopback endpoints"
        );
        tcp.set_nonblocking(true)?;
        tcp.set_nodelay(true)?;
        for (s, port) in udp.iter().zip(51000..=51002) {
            ensure!(
                s.local_addr()? == (local, port).into(),
                "unexpected UDP binding on port {port}"
            );
            s.set_nonblocking(true)?;
        }
        Ok(Self { tcp, udp, peer })
    }
}

impl Transport for NativeSockets {
    type Handle = usize;
    fn connected(&self) -> bool {
        true
    }
    fn requires_session_reply(&self) -> bool {
        true
    }
    fn poll(&mut self, _: smoltcp::time::Instant) -> Result<Vec<u8>> {
        let mut buf = [0; 16384];
        match self.tcp.read(&mut buf) {
            Ok(0) => bail!("host closed LRP control connection"),
            Ok(n) => Ok(buf[..n].to_vec()),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(Vec::new()),
            Err(e) => Err(e.into()),
        }
    }
    fn send(&mut self, data: &[u8]) -> Result<usize> {
        match self.tcp.write(data) {
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(0),
            other => Ok(other?),
        }
    }
    fn open_udp(&mut self, port: u16) -> Result<usize> {
        ensure!((51000..=51002).contains(&port), "unsupported UDP port {port}");
        Ok(usize::from(port - 51000))
    }
    fn receive_udp(&mut self, handle: usize) -> Result<Vec<Vec<u8>>> {
        let mut out = Vec::new();
        let mut buf = [0; 65536];
        for _ in 0..64 {
            match self.udp[handle].recv_from(&mut buf) {
                Ok((n, src)) if src.ip() == self.peer => out.push(buf[..n].to_vec()),
                Ok(_) => continue,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) => return Err(e.into()),
            }
        }
        Ok(out)
    }
    fn send_udp(&mut self, h: usize, data: &[u8], host: [u8; 4], port: u16) -> Result<bool> {
        ensure!(host == self.peer.octets() && port != 0, "invalid host UDP endpoint");
        match self.udp[h].send_to(data, (self.peer, port)) {
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(false),
            other => Ok(other? == data.len()),
        }
    }
}

pub struct SessionStats<'a> {
    pub udp: u64,
    pub video: u64,
    pub audio: u64,
    pub lsp: &'a lsp::Reassembler,
}

pub struct Session {
    pub start: Instant,
    pub seconds: u64,
    pub request: Vec<u8>,
    pub self_uid: Option<[u8; 16]>,
    pub host_ref: Option<[u8; 16]>,
    pub game_app_id: Option<u64>,
    pub game_variant: u8,
    pub request_session: bool,
    pub probe_control: bool,
    pub receive_kbps: u32,
    pub virtual_style: VirtualStyle,
    pub controller_colors: [u32; 4],
    pub hooks: Option<Hooks>,
}

fn enqueue_control(buf: &mut Vec<u8>, sent: &mut usize, frame: &[u8]) {
    if *sent >= buf.len() {
        buf.clear();
        *sent = 0;
    }
    buf.extend_from_slice(frame);
}

fn smol_now(start: Instant) -> smoltcp::time::Instant {
    smoltcp::time::Instant::from_millis(start.elapsed().as_millis() as i64)
}

impl Session {
    pub fn run<N: Transport>(
        self,
        mut net: Option<N>,
        mut peer_ip: Option<[u8; 4]>,
        mut pump: impl FnMut(
            &mut Option<N>,
            &mut Option<[u8; 4]>,
            Option<SessionStats<'_>>,
        ) -> Result<Duration>,
    ) -> Result<(Option<N>, u64)> {
        let Self {
            start,
            seconds,
            request,
            self_uid,
            host_ref,
            game_app_id,
            game_variant,
            request_session,
            probe_control,
            receive_kbps,
            virtual_style,
            controller_colors,
            hooks,
        } = self;

        let mut game_context: Option<[u8; 128]> = None;
        let mut metadata_queue: VecDeque<(Vec<u8>, Option<[u8; 128]>)> = VecDeque::new();
        let mut metadata_in_flight: Option<Instant> = None;

        let mut decoder = ControlDecoder::default();
        let mut tcp_connected = false;
        let deadline = start + Duration::from_secs(seconds);
        let mut connect_request = Some(request);
        let mut request = Vec::new();
        let mut sent = 0;
        let mut pre_connect_cover_sent: Option<Instant> = None;

        // Send read-only Game Info (subtype 2) FIRST while Switch 2 is in Ready state (before Connect subtype 1).
        if request_session
            && let Some(app_id) = game_app_id
            && let Ok(ctx) = lrp::build_application_context(app_id)
            && let Ok(frame) = lrp::game_info_request_with_serial(app_id, game_variant, &ctx, 1)
        {
            game_context = Some(ctx);
            request = frame;
            pre_connect_cover_sent = Some(Instant::now());
            tracing::info!(
                app_id = format_args!("{app_id:016X}"),
                variant = game_variant,
                "queued Ready-state game cover request before Connect"
            );
        } else if let Some(conn) = connect_request.take() {
            request = conn;
        }
        let mut udp = None;
        let mut udp_count = 0u64;
        let mut lsp = lsp::Reassembler::default();
        let mut video_count = 0u64;
        let mut audio_count = 0u64;
        let mut session_info: Option<lrp::SessionInfo> = None;
        let mut stream_id = None;
        let mut next_ntp = start;
        let mut next_input = start;
        let mut clock_offset = None;
        let mut best_rtt = u64::MAX;
        let mut input_sequence = 0u32;
        let mut input_encoder = feedback::Encoder::default();
        let mut input_packets = 0u64;
        let mut video_dropped = 0u64;
        let mut audio_dropped = 0u64;
        let mut next_stats = start + Duration::from_secs(3);
        let mut next_qos = start;
        let mut qos_gaps = 0u64;
        let mut quality_ctl = quality::Controller::new(receive_kbps);
        let mut last_capacity = 0u32;
        let mut control_serial = 2u16;
        let mut recovery = quality::Recovery::new(start);

        while (seconds == 0 || Instant::now() < deadline)
            && !cancel::requested()
            && hooks
                .as_ref()
                .is_none_or(|h| !h.stop.load(Ordering::Relaxed))
        {
            let delay = pump(
                &mut net,
                &mut peer_ip,
                Some(SessionStats {
                    udp: udp_count,
                    video: video_count,
                    audio: audio_count,
                    lsp: &lsp,
                }),
            )?;

            if let Some(n) = &mut net {
                if request_session && udp.is_none() {
                    udp = Some((n.open_udp(51000)?, n.open_udp(51001)?, n.open_udp(51002)?));
                }
                if n.requires_session_reply() && Instant::now() >= next_stats {
                    tracing::info!(
                        clock_synced = clock_offset.is_some(),
                        input_tx = input_packets,
                        udp_rx = udp_count,
                        video = video_count,
                        audio = audio_count,
                        lsp_gaps = lsp.gaps,
                        dropped = video_dropped,
                        "live session metrics"
                    );
                    next_stats = Instant::now() + Duration::from_secs(3);
                }

                let data = n.poll(smol_now(start))?;
                if n.connected() && !tcp_connected {
                    tcp_connected = true;
                    tracing::info!("LRP TCP control connection established");
                }
                if (probe_control || request_session) && n.connected() && sent < request.len() {
                    sent += n.send(&request[sent..])?;
                    if sent == request.len() {
                        tracing::info!(session = request_session, "LRP control request sent");
                    }
                }
                // Fallback: if Ready-state game cover query did not receive a reply within 900ms,
                // proceed immediately with Connect (subtype 1) so joining is never delayed.
                if let Some(started) = pre_connect_cover_sent
                    && sent == request.len()
                    && started.elapsed() >= Duration::from_millis(900)
                {
                    tracing::warn!("Ready-state game cover query timed out; proceeding with Connect");
                    pre_connect_cover_sent = None;
                    if let Some(conn) = connect_request.take() {
                        enqueue_control(&mut request, &mut sent, &conn);
                    }
                }
                // Dispatch next queued LRP metadata query sequentially (1 in flight at a time)
                if session_info.is_some()
                    && sent == request.len()
                    && metadata_in_flight
                        .is_none_or(|t| t.elapsed() >= Duration::from_millis(1200))
                    && let Some((next_frame, next_ctx)) = metadata_queue.pop_front()
                {
                    let is_cover = next_ctx.is_some();
                    if let Some(ctx) = next_ctx {
                        game_context = Some(ctx);
                    }
                    tracing::info!(
                        kind = if is_cover { "game_info" } else { "user_profile" },
                        bytes = next_frame.len(),
                        "dispatching sequential LRP metadata request"
                    );
                    enqueue_control(&mut request, &mut sent, &next_frame);
                    metadata_in_flight = Some(Instant::now());
                }

                if let Some((feedback_sock, media_sock, ntp_sock)) = udp
                    && (!n.requires_session_reply() || session_info.is_some())
                {
                    if let (Some(session), Some(ip)) = (&session_info, peer_ip) {
                        let local_ns = start.elapsed().as_nanos() as u64;
                        if Instant::now() >= next_ntp {
                            n.send_udp(
                                ntp_sock,
                                &feedback::ntp_request(local_ns),
                                ip,
                                session.ntp_port,
                            )?;
                            next_ntp = Instant::now()
                                + Duration::from_millis(if clock_offset.is_none() { 30 } else { 1000 });
                        }
                        for packet in n.receive_udp(ntp_sock)? {
                            if let Ok((offset, rtt)) =
                                feedback::ntp_offset(&packet, start.elapsed().as_nanos() as u64)
                                && rtt < best_rtt
                            {
                                best_rtt = rtt;
                                clock_offset = Some(offset);
                            }
                        }
                        if let Some(offset) = clock_offset
                            && Instant::now() >= next_input
                        {
                            let controls = hooks
                                .as_ref()
                                .map(|h| h.controls.lock().unwrap().clone())
                                .filter(|v| !v.is_empty())
                                .unwrap_or_else(|| vec![Controls::default()]);
                            input_sequence = input_sequence.wrapping_add(1);
                            let mut next_encoder = input_encoder.clone();
                            let packet = next_encoder.packet_multi(
                                &controls,
                                input_sequence as u64,
                                input_sequence,
                                (local_ns as i128 + offset).max(0) as u64,
                                local_ns,
                            )?;
                            if n.send_udp(feedback_sock, &packet, ip, session.feedback_port)? {
                                input_encoder = next_encoder;
                                input_packets += 1;
                            }
                            next_input = Instant::now() + Duration::from_millis(8);
                        }
                    }

                    for (handle, label) in [(feedback_sock, "feedback"), (media_sock, "media")] {
                        for packet in n.receive_udp(handle)? {
                            udp_count += 1;
                            if udp_count < 4 {
                                tracing::debug!(channel = label, bytes = packet.len(), "UDP packet received");
                            }
                            if packet.starts_with(&[0xec, 0xc2]) {
                                for unit in lsp.push_resilient(&packet) {
                                    if unit.stream == 0 {
                                        let keyframe =
                                            diagnose::nal_types(&unit.payload).any(|n| n == 5);
                                        recovery.observe(unit.sequence, keyframe);
                                        video_count += 1;
                                        if video_count <= 3 || video_count.is_multiple_of(120) {
                                            tracing::debug!(
                                                unit = video_count,
                                                bytes = unit.payload.len(),
                                                kind = unit.kind,
                                                "H.264 access unit received"
                                            );
                                        }
                                        if let Some(h) = &hooks {
                                            let sequence = unit.sequence;
                                            if h.video.try_send(unit).is_err() {
                                                video_dropped += 1;
                                                recovery.dropped(sequence);
                                            }
                                        }
                                    } else if unit.stream == 1 {
                                        audio_count += 1;
                                        if let Some(sender) =
                                            hooks.as_ref().and_then(|h| h.audio.as_ref())
                                            && sender.try_send(unit).is_err()
                                        {
                                            audio_dropped += 1;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                if !data.is_empty() {
                    for record in decoder.push(&data)? {
                        let (kind, payload) = flat::envelope(&record.body)?;
                        tracing::debug!(
                            body_bytes = record.body.len(),
                            envelope_type = kind,
                            "LRP record received (host signature verification not implemented)"
                        );
                        if kind == 4
                            && let Some(stream) = lrp::VideoStream::notice(payload)?
                        {
                            tracing::info!(
                                stream_id = format_args!("{:08x}", stream.id),
                                width = stream.width,
                                height = stream.height,
                                "host video stream format notice"
                            );
                            if stream_id != Some(stream.id) {
                                stream_id = Some(stream.id);
                                control_serial = control_serial.wrapping_add(1).max(1);
                                enqueue_control(
                                    &mut request,
                                    &mut sent,
                                    &lrp::request_keyframe(stream.id, control_serial)?,
                                );
                            }
                        }
                        if kind == 3
                            && let Some(header) = payload.table(0)?
                        {
                            let status = header.u16(3, 0)?;
                            let subtype = payload.u8(1, 0)?;
                            tracing::info!(
                                status = status,
                                subtype = subtype,
                                "LRP control response received"
                            );
                            if subtype == 1 {
                                ensure!(
                                    status == 200,
                                    "LRP request rejected (unverified signature), status={status}"
                                );
                                if request_session {
                                    let session = lrp::SessionInfo::decode(
                                        payload.table(2)?.context("session reply body missing")?,
                                    )?;
                                    tracing::info!(
                                        feedback_port = session.feedback_port,
                                        ntp_port = session.ntp_port,
                                        member_refs = session.member_refs.len(),
                                        "GameShare session established"
                                    );
                                    if let Some(tx) =
                                        hooks.as_ref().and_then(|h| h.profile_events.as_ref())
                                    {
                                        let _ = tx.try_send(RoomProfileEvent::MembersDiscovered {
                                            member_refs: session.member_refs.clone(),
                                        });
                                    }
                                    enqueue_control(
                                        &mut request,
                                        &mut sent,
                                        &lrp::controller_info_custom(
                                            virtual_style,
                                            controller_colors,
                                        )?,
                                    );
                                    // Query host (from LDN beacon) + all joined member profiles (names + 180x180 JPEGs)
                                    let mut refs_to_query: Vec<[u8; 16]> = Vec::new();
                                    if let Some(hr) = host_ref
                                        && hr.iter().any(|&b| b != 0)
                                        && Some(hr) != self_uid
                                    {
                                        refs_to_query.push(hr);
                                    }
                                    for member_ref in &session.member_refs {
                                        if Some(*member_ref) == self_uid
                                            || !member_ref.iter().any(|&b| b != 0)
                                            || refs_to_query.contains(member_ref)
                                        {
                                            continue;
                                        }
                                        refs_to_query.push(*member_ref);
                                    }
                                    for target_ref in &refs_to_query {
                                        control_serial = control_serial.wrapping_add(1).max(1);
                                        if let Ok(req_frame) = lrp::user_profile_request_with_serial(
                                            target_ref,
                                            control_serial,
                                        ) {
                                            metadata_queue.push_back((req_frame, None));
                                        }
                                    }
                                    session_info = Some(session);
                                }
                            } else if subtype == 2 {
                                metadata_in_flight = None;
                                if status == 200 {
                                    match lrp::parse_game_info_reply(
                                        &record.body,
                                        game_context.as_ref(),
                                    ) {
                                        Ok(info) => {
                                            tracing::info!(
                                                title = info.title.as_deref().unwrap_or(""),
                                                cover_bytes = info.icon_jpeg.len(),
                                                "decoded Switch 2 game cover and title"
                                            );
                                            if let Some(tx) = hooks
                                                .as_ref()
                                                .and_then(|h| h.profile_events.as_ref())
                                            {
                                                let _ =
                                                    tx.try_send(RoomProfileEvent::GameInfo(info));
                                            }
                                        }
                                        Err(err) => {
                                            tracing::warn!(
                                                error = %err,
                                                "failed to decode game info/cover response"
                                            );
                                        }
                                    }
                                } else {
                                    tracing::warn!(
                                        status = status,
                                        "game info/cover query returned non-200 status"
                                    );
                                }
                                // Immediately follow up with Connect (subtype 1) on the same socket
                                if pre_connect_cover_sent.take().is_some()
                                    && let Some(conn) = connect_request.take()
                                {
                                    enqueue_control(&mut request, &mut sent, &conn);
                                }
                            } else if subtype == 3 {
                                metadata_in_flight = None;
                                if status == 200 {
                                    match lrp::parse_user_profiles_reply(&record.body) {
                                        Ok(profiles) => {
                                            for prof in profiles {
                                                tracing::info!(
                                                    name = %prof.name,
                                                    avatar_bytes = prof.avatar_jpeg.len(),
                                                    "decoded Switch 2 participant profile"
                                                );
                                                if let Some(tx) = hooks
                                                    .as_ref()
                                                    .and_then(|h| h.profile_events.as_ref())
                                                {
                                                    let _ = tx.try_send(
                                                        RoomProfileEvent::UserProfile(prof),
                                                    );
                                                }
                                            }
                                        }
                                        Err(err) => {
                                            tracing::warn!(
                                                error = %err,
                                                "failed to decode participant profile response"
                                            );
                                        }
                                    }
                                } else {
                                    tracing::warn!(
                                        status = status,
                                        "participant profile query returned non-200 status"
                                    );
                                }
                            } else {
                                ensure!(
                                    status == 200,
                                    "LRP request rejected (unverified signature), status={status}"
                                );
                            }
                        }
                    }
                }

                if let Some(stream) = stream_id
                    && udp_count > 0
                    && sent == request.len()
                    && Instant::now() >= next_qos
                {
                    let missing = lsp.gaps.saturating_sub(qos_gaps);
                    let flags = if missing > 0 || delay >= Duration::from_millis(60) {
                        4
                    } else {
                        0
                    };
                    qos_gaps = lsp.gaps;
                    let capacity = quality_ctl.update(missing, delay);
                    if capacity != last_capacity {
                        tracing::info!(
                            target_kbps = capacity / 1000,
                            recent_gaps = missing,
                            transit_delay_ms = delay.as_millis() as u64,
                            "updated video receive capacity target"
                        );
                        last_capacity = capacity;
                    }
                    control_serial = control_serial.wrapping_add(1).max(1);
                    request = lrp::qos(stream, control_serial, flags, capacity, 100_000)?;
                    if let Some((first, last)) = recovery.request(Instant::now()) {
                        control_serial = control_serial.wrapping_add(1).max(1);
                        request.extend(lrp::invalidate(stream, control_serial, first, last)?);
                        tracing::debug!(
                            first_frame = first,
                            last_frame = last,
                            "requested video reference recovery"
                        );
                    }
                    sent = 0;
                    next_qos = Instant::now() + Duration::from_millis(500);
                }
            }
        }

        pump(&mut net, &mut peer_ip, None)?;
        tracing::info!(
            udp_rx = udp_count,
            video_units = video_count,
            audio_units = audio_count,
            lsp_gaps = lsp.gaps,
            lsp_invalid = lsp.invalid,
            lsp_malformed = lsp.malformed,
            input_tx = input_packets,
            clock_synced = clock_offset.is_some(),
            video_dropped = video_dropped,
            audio_dropped = audio_dropped,
            "session summary"
        );
        ensure!(tcp_connected, "LRP TCP connection was not established");
        Ok((net, video_count))
    }
}

pub struct BridgeOptions {
    pub name: String,
    pub avatar_jpeg: Vec<u8>,
    pub port: String,
    pub baud: u32,
    pub channels: String,
    pub scan_seconds: u64,
    pub seconds: u64,
    pub output: Option<PathBuf>,
    pub probe_control: bool,
    pub request_session: bool,
    pub link_baud: Option<u32>,
    pub receive_kbps: u32,
    pub video_size: (u32, u32),
    pub virtual_style: VirtualStyle,
    pub controller_colors: [u32; 4],
}

/// Run a GameShare session through an ESP32/FX2LP serial bridge (migrated from NS2GameShare).
pub fn run_bridge(
    keys: &Keys,
    passphrase: &[u8],
    options: BridgeOptions,
    hooks: Option<Hooks>,
) -> Result<()> {
    deckshare_core::profile::validate_name(&options.name)?;
    ensure!(
        (600..=2000).contains(&options.receive_kbps),
        "receive-kbps must be 600..=2000"
    );
    ensure!(
        (320..=1920).contains(&options.video_size.0)
            && (180..=1080).contains(&options.video_size.1),
        "invalid video size"
    );
    ensure!(
        (16..=64).contains(&passphrase.len()),
        "passphrase must contain 16..=64 raw bytes"
    );

    let mut radio = Radio::open(&options.port, options.baud)?;
    let hello = radio.greet()?;
    tracing::info!(greeting = %hello, "bridge greeted");
    for c in [
        "stop",
        "mode monitor",
        "sta leave",
        "filter 5",
        "rssi -90",
        "mac clear",
    ] {
        radio.command(c)?;
    }
    if let Some(rate) = options.link_baud
        && hello.contains("port=uart")
    {
        radio.switch_baud(rate)?;
    }

    let mut channels: Vec<u8> = options
        .channels
        .split(',')
        .map(str::parse)
        .collect::<std::result::Result<_, _>>()?;
    if hello.contains("board=basic") {
        channels.retain(|ch| *ch <= 14);
    }
    ensure!(
        !channels.is_empty() && channels.len() <= 32,
        "invalid channel list"
    );
    let cmd = if channels.len() == 1 {
        format!("ch {}", channels[0])
    } else {
        format!(
            "hop 200 {}",
            channels
                .iter()
                .map(u8::to_string)
                .collect::<Vec<_>>()
                .join(",")
        )
    };
    radio.command(&cmd)?;
    radio.command("start")?;
    tracing::info!("scanning for Switch 2 GameShare hosts via ESP32 bridge");

    let deadline = Instant::now() + Duration::from_secs(options.scan_seconds);
    let host = 'scan: loop {
        ensure!(
            !cancel::requested()
                && hooks
                    .as_ref()
                    .is_none_or(|h| !h.stop.load(Ordering::Relaxed)),
            "cancelled"
        );
        ensure!(
            options.scan_seconds == 0 || Instant::now() < deadline,
            "GameShare host not found before scan timeout"
        );
        for (kind, p) in radio.poll()? {
            if kind == wire::PKT && p.len() >= 24 && ldn::is_advertisement(&p[24..]) {
                let h = Host::decode(&p[24..], p[10], keys)?;
                if MatchingInfo::decode(&h.app).is_ok() {
                    break 'scan h;
                }
            }
        }
    };
    let info = MatchingInfo::decode(&host.app)?;
    tracing::info!(
        channel = host.channel,
        game_id = %info.app_id,
        width = info.width,
        height = info.height,
        fps = info.fps,
        control_port = info.control_port,
        "discovered GameShare host"
    );

    let mut station_mac = [0x98, 0xb6, 0xe9, 0, 0, 0];
    loop {
        getrandom::fill(&mut station_mac[3..]).map_err(|_| anyhow::anyhow!("random source failed"))?;
        if !host.nodes.iter().any(|(mac, _)| *mac == station_mac) {
            break;
        }
    }
    radio.command(&format!("sta macset {}", ldn::mac(&station_mac)))?;
    let line = radio.command("sta mac")?;
    let mac: [u8; 6] = ldn::unhex(
        &line
            .split_whitespace()
            .last()
            .context("missing station MAC")?
            .replace(':', ""),
    )?
    .try_into()
    .map_err(|_| anyhow::anyhow!("invalid station MAC"))?;
    let tk = host.tk(keys, passphrase)?;
    radio.command(&format!(
        "sta set {} {} {} {}",
        host.ssid(),
        ldn::mac(&host.bssid),
        host.channel,
        ldn::hex(&tk)
    ))?;
    radio.command("sta join")?;

    let deadline = Instant::now() + Duration::from_secs(40);
    'join: loop {
        ensure!(
            !cancel::requested()
                && hooks
                    .as_ref()
                    .is_none_or(|h| !h.stop.load(Ordering::Relaxed)),
            "cancelled"
        );
        ensure!(Instant::now() < deadline, "station join timeout");
        for (kind, p) in radio.poll()? {
            if kind == wire::EVENT {
                let ev = String::from_utf8_lossy(&p);
                tracing::debug!(event = %ev, "bridge radio event");
                if ev.starts_with("sta linked") {
                    break 'join;
                }
                ensure!(!ev.starts_with("sta join fail"), "station join failed");
            }
        }
    }
    radio.command("filter 1")?;

    let auth = host.auth(keys, mac, &options.name)?;
    let start = Instant::now();
    let mut next_auth = start;
    let mut attempts = 0u32;
    let mut authenticated = false;
    let mut writer = options.output.map(|p| pcap::Writer::create(&p)).transpose()?;
    let (request, self_uid) = if options.request_session {
        let (r, uid) = lrp::session_request_with_avatar(
            &options.name,
            &options.avatar_jpeg,
            51000,
            51001,
            options.video_size.0,
            options.video_size.1,
        )?;
        (r, Some(uid))
    } else {
        (lrp::host_information_request(&info.host_user)?, None)
    };
    let mut next_health = start + Duration::from_secs(5);

    let session = Session {
        start,
        seconds: options.seconds,
        request,
        self_uid,
        host_ref: Some(info.host_user),
        game_app_id: u64::from_str_radix(&info.app_id, 16).ok(),
        game_variant: info.variant,
        request_session: options.request_session,
        probe_control: options.probe_control,
        receive_kbps: options.receive_kbps,
        virtual_style: options.virtual_style,
        controller_colors: options.controller_colors,
        hooks,
    };

    let (net, _) = session.run(None, None, |net: &mut Option<Network>, peer_ip, stats| {
        if let Some(n) = net {
            while let Some(p) = n.device.tx.pop_front() {
                if let Some(w) = &mut writer {
                    w.packet(&p)?;
                }
                radio.ethernet(&p)?;
            }
        }
        let Some(stats) = stats else {
            return Ok(Duration::ZERO);
        };
        if Instant::now() >= next_health {
            radio.send("hello")?;
            radio.send("sta stats")?;
            let rs = radio.stats();
            tracing::info!(
                d2h_gaps = rs.d2h_gaps,
                bad_crc = rs.bad_crc,
                bad_header = rs.bad_header,
                udp_rx = stats.udp,
                video_units = stats.video,
                lsp_gaps = stats.lsp.gaps,
                lsp_invalid = stats.lsp.invalid,
                lsp_malformed = stats.lsp.malformed,
                "bridge link status"
            );
            next_health = Instant::now() + Duration::from_secs(5);
        }
        if !authenticated && Instant::now() >= next_auth {
            ensure!(attempts < 3, "LDN authentication timed out");
            radio.ethernet(&auth.request)?;
            attempts += 1;
            next_auth = Instant::now() + Duration::from_millis(700);
        }
        for (kind, p) in radio.poll()? {
            match kind {
                wire::D2H => {
                    let eth = radio.receive_ethernet(&p)?;
                    if let Some(w) = &mut writer {
                        w.packet(eth)?;
                    }
                    if !authenticated
                        && let Some(status) = auth.verify(eth)?
                    {
                        ensure!(status == 0, "LDN authentication rejected with status {status}");
                        authenticated = true;
                        tracing::info!("LDN authentication succeeded (GCM response verified)");
                    }
                    if authenticated && let Some(n) = net.as_mut() {
                        Network::receive(n, eth)?;
                    }
                }
                wire::PKT if p.len() >= 24 && authenticated && net.is_none() => {
                    let f = &p[24..];
                    if ldn::is_advertisement(f) && f[10..16] == host.bssid {
                        let updated = Host::decode(f, p[10], keys)?;
                        ensure!(
                            updated.session == host.session,
                            "host session changed; reconnect required"
                        );
                        if let Some(ip) = updated.ip(&mac) {
                            let host_ip = updated.ip(&host.bssid).context("host IPv4 missing")?;
                            tracing::info!(
                                local_ip = %Ipv4Addr::from(ip),
                                host_ip = %Ipv4Addr::from(host_ip),
                                "assigned link-local IPv4 address"
                            );
                            *net = Some(Network::new(
                                mac,
                                ip,
                                host_ip,
                                info.control_port,
                                smol_now(start),
                            )?);
                            *peer_ip = Some(host_ip);
                        }
                    }
                }
                wire::EVENT => {
                    let ev = String::from_utf8_lossy(&p);
                    if ev.starts_with("sta disconnected")
                        || ev.starts_with("sta native disconnect")
                        || ev.starts_with("sta link dropped")
                    {
                        bail!("bridge station disconnected")
                    }
                }
                _ => {}
            }
        }
        Ok(radio.take_transit_delay())
    })?;

    tracing::info!(stats = %radio.stats(), "bridge radio summary");
    ensure!(authenticated, "LDN authentication was not verified");
    let n = net.context("IPv4 assignment not observed")?;
    tracing::info!(tcp_state = ?n.state(), received_bytes = n.received, "bridge TCP summary");
    Ok(())
}
