//! ESP32 native USB / UART radio bridge client with unified English structured logging.
use crate::wire;
use anyhow::{Context, Result, bail};
use deckshare_core::quality::TransitDelay;
use std::{
    collections::VecDeque,
    fmt,
    io::{Read, Write},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RadioStats {
    pub d2h_gaps: u64,
    pub bad_crc: u64,
    pub bad_header: u64,
}

impl fmt::Display for RadioStats {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "d2h_gaps={} bad_crc={} bad_header={}",
            self.d2h_gaps, self.bad_crc, self.bad_header
        )
    }
}

pub struct Radio {
    port: Box<dyn serialport::SerialPort>,
    decoder: wire::Decoder,
    seq: u32,
    pub rx_missing: u64,
    last_rx: Option<u32>,
    pending: VecDeque<(u8, Vec<u8>)>,
    baseline_baud: u32,
    restore_baud: Option<u32>,
    transit: TransitDelay,
}

impl Radio {
    pub fn open(port: &str, baud: u32) -> Result<Self> {
        let detected;
        let port = if port.eq_ignore_ascii_case("auto") {
            let ports: Vec<_> = serialport::available_ports()?
                .into_iter()
                .filter(|p| {
                    matches!(
                        &p.port_type,
                        serialport::SerialPortType::UsbPort(u) if u.vid == 0x303a && u.pid == 0x1001
                    )
                })
                .collect();
            anyhow::ensure!(
                ports.len() == 1,
                "native ESP32 USB port is absent or ambiguous; specify --port explicitly"
            );
            detected = ports[0].port_name.clone();
            detected.as_str()
        } else {
            port
        };
        tracing::info!(port = port, baud = baud, "opening ESP32 bridge port");
        let p = serialport::new(port, baud)
            .dtr_on_open(false)
            .timeout(Duration::from_millis(2))
            .open()
            .with_context(|| format!("failed to open serial port {port}"))?;
        Ok(Self {
            port: p,
            decoder: Default::default(),
            seq: 0,
            rx_missing: 0,
            last_rx: None,
            pending: VecDeque::new(),
            baseline_baud: baud,
            restore_baud: None,
            transit: TransitDelay::new(Instant::now()),
        })
    }

    pub fn send(&mut self, line: &str) -> Result<()> {
        let mut bytes = line.as_bytes().to_vec();
        bytes.push(b'\n');
        self.port
            .write_all(&bytes)
            .context("serial command write failed")?;
        Ok(())
    }

    pub fn greet(&mut self) -> Result<String> {
        for _ in 0..2 {
            self.send("\nhello")?;
            let until = Instant::now() + Duration::from_millis(500);
            while Instant::now() < until {
                for (kind, p) in self.read_frames()? {
                    if kind == wire::TEXT {
                        let s = String::from_utf8_lossy(&p).trim().to_owned();
                        if s.starts_with("ok hello") {
                            return Ok(s);
                        }
                    }
                }
            }
        }
        bail!("device hello timeout at configured UART rate")
    }

    pub fn switch_baud(&mut self, baud: u32) -> Result<()> {
        anyhow::ensure!(
            (1_000_000..=4_000_000).contains(&baud),
            "unsupported UART baud rate"
        );
        let old = self.port.baud_rate()?;
        if old == baud {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
        let expected = format!("ok baud {baud}");
        let reply = self.command(&format!("baud {baud}"))?;
        anyhow::ensure!(reply == expected, "unexpected baud acknowledgement");
        self.port.set_baud_rate(baud)?;
        std::thread::sleep(Duration::from_millis(10));
        self.send("hello")?;
        let until = Instant::now() + Duration::from_secs(1);
        while Instant::now() < until {
            for (kind, p) in self.read_frames()? {
                if kind == wire::TEXT && p.starts_with(b"ok hello") {
                    self.restore_baud = Some(self.baseline_baud);
                    tracing::info!(baud = baud, "switched bridge UART baud rate");
                    return Ok(());
                }
            }
        }
        self.port.set_baud_rate(old)?;
        bail!("UART rate change was not confirmed")
    }

    fn read_frames(&mut self) -> Result<Vec<(u8, Vec<u8>)>> {
        let mut b = [0; 16384];
        match self.port.read(&mut b) {
            Ok(n) => Ok(self.decoder.push(&b[..n])),
            Err(e) if e.kind() == std::io::ErrorKind::TimedOut => Ok(Vec::new()),
            Err(e) => Err(e).context("serial read failed"),
        }
    }

    pub fn poll(&mut self) -> Result<Vec<(u8, Vec<u8>)>> {
        if !self.pending.is_empty() {
            return Ok(self.pending.drain(..).collect());
        }
        self.read_frames()
    }

    pub fn command(&mut self, line: &str) -> Result<String> {
        self.send(line)?;
        let until = Instant::now() + Duration::from_secs(4);
        while Instant::now() < until {
            let mut reply = None;
            for (kind, p) in self.read_frames()? {
                if kind == wire::TEXT {
                    let s = String::from_utf8_lossy(&p).trim().to_owned();
                    if s.starts_with("err") {
                        bail!("device command rejected")
                    }
                    if s.starts_with("ok") {
                        reply = Some(s);
                    }
                } else {
                    if self.pending.len() == 256 {
                        bail!("device event queue full")
                    }
                    self.pending.push_back((kind, p));
                }
            }
            if let Some(s) = reply {
                return Ok(s);
            }
        }
        bail!("device command timeout")
    }

    pub fn ethernet(&mut self, eth: &[u8]) -> Result<()> {
        self.seq = self.seq.wrapping_add(1);
        self.port
            .write_all(&wire::ethernet_tx(eth, self.seq)?)
            .context("serial Ethernet write failed")?;
        Ok(())
    }

    pub fn receive_ethernet<'a>(&mut self, p: &'a [u8]) -> Result<&'a [u8]> {
        let (seq, eth) = wire::ethernet_rx(p)?;
        self.transit
            .observe(u64::from_le_bytes(p[..8].try_into()?), Instant::now());
        if let Some(last) = self.last_rx {
            let delta = seq.wrapping_sub(last);
            if delta > 0 && delta < 0x80000000 {
                self.rx_missing += (delta - 1) as u64;
                self.last_rx = Some(seq);
            }
        } else {
            self.last_rx = Some(seq);
        }
        Ok(eth)
    }

    pub fn take_transit_delay(&mut self) -> Duration {
        self.transit.take_peak()
    }

    pub fn stats(&self) -> RadioStats {
        RadioStats {
            d2h_gaps: self.rx_missing,
            bad_crc: self.decoder.bad_crc,
            bad_header: self.decoder.malformed,
        }
    }
}

impl Drop for Radio {
    fn drop(&mut self) {
        for line in ["sta leave", "mode monitor", "stop"] {
            let _ = self.send(line);
        }
        let _ = self.port.flush();
        if let Some(baud) = self.restore_baud.take() {
            std::thread::sleep(Duration::from_millis(100));
            if self.send(&format!("baud {baud}")).is_ok() {
                let expected = format!("ok baud {baud}");
                let until = Instant::now() + Duration::from_secs(1);
                'restore: while Instant::now() < until {
                    if let Ok(frames) = self.read_frames() {
                        for (kind, p) in frames {
                            if kind == wire::TEXT && p == expected.as_bytes() {
                                let _ = self.port.set_baud_rate(baud);
                                break 'restore;
                            }
                        }
                    } else {
                        break;
                    }
                }
            }
        }
    }
}
