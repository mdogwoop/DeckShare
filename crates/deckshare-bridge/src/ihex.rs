//! Intel HEX parser for FX2LP RAM firmware images (preserved from NS2GameShare).
use anyhow::{Context, Result, bail, ensure};

#[derive(Debug, PartialEq, Eq)]
pub struct Segment {
    pub address: u16,
    pub bytes: Vec<u8>,
}

pub fn parse(text: &str) -> Result<Vec<Segment>> {
    let mut segments: Vec<Segment> = Vec::new();
    let mut ended = false;
    for (line_no, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        ensure!(!ended, "unexpected Intel HEX record after EOF at line {}", line_no + 1);
        let hex = line
            .strip_prefix(':')
            .with_context(|| format!("missing ':' prefix at line {}", line_no + 1))?;
        let bytes = deckshare_core::ldn::unhex(hex)?;
        ensure!(bytes.len() >= 5, "short Intel HEX record at line {}", line_no + 1);
        let len = usize::from(bytes[0]);
        ensure!(bytes.len() == len + 5, "Intel HEX byte count mismatch at line {}", line_no + 1);
        let sum: u8 = bytes.iter().fold(0u8, |acc, &b| acc.wrapping_add(b));
        ensure!(sum == 0, "Intel HEX checksum mismatch at line {}", line_no + 1);
        let addr = u16::from_be_bytes([bytes[1], bytes[2]]);
        match bytes[3] {
            0x00 => {
                let data = &bytes[4..4 + len];
                if let Some(last) = segments.last_mut()
                    && usize::from(last.address) + last.bytes.len() == usize::from(addr)
                {
                    last.bytes.extend_from_slice(data);
                } else {
                    segments.push(Segment {
                        address: addr,
                        bytes: data.to_vec(),
                    });
                }
            }
            0x01 => ended = true,
            kind => bail!("unsupported Intel HEX record type 0x{kind:02x}"),
        }
    }
    ensure!(ended, "missing Intel HEX EOF record");
    Ok(segments)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_contiguous_intel_hex() {
        let text = ":020000001234B8\n:0200020056782E\n:00000001FF\n";
        let segs = parse(text).unwrap();
        assert_eq!(segs.len(), 1);
        assert_eq!(segs[0].address, 0);
        assert_eq!(segs[0].bytes, vec![0x12, 0x34, 0x56, 0x78]);
    }
}
