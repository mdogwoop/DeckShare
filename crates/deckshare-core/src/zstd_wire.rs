//! Pure-Rust Zstandard (RFC 8878) framing and bounded decompression.
//! Avoids C compiler dependencies (zstd-sys) so DeckShare builds cleanly on SteamOS.
use anyhow::{Context, Result, ensure};
use std::io::Read;

const ZSTD_MAGIC: [u8; 4] = [0x28, 0xb5, 0x2f, 0xfd];
const MAX_RAW_BLOCK: usize = 128 * 1024;

/// Bounded Zstandard decompression into memory.
pub fn decompress_bounded(input: &[u8], max_bytes: usize) -> Result<Vec<u8>> {
    ensure!(
        input.len() >= 4 && input[..4] == ZSTD_MAGIC,
        "missing Zstandard frame magic"
    );
    let decoder =
        ruzstd::decoding::StreamingDecoder::new(input).context("invalid Zstandard header")?;
    let mut out = Vec::new();
    decoder
        .take((max_bytes + 1) as u64)
        .read_to_end(&mut out)
        .context("Zstandard decompression failed")?;
    ensure!(
        out.len() <= max_bytes,
        "Zstandard payload exceeds limit of {max_bytes} bytes"
    );
    Ok(out)
}

/// Encode bytes into a valid RFC 8878 Zstandard frame (using Raw/RLE blocks).
/// Valid for any compliant Zstandard decoder including Switch 2 and libzstd.
pub fn compress_frame(input: &[u8]) -> Result<Vec<u8>> {
    ensure!(input.len() <= u32::MAX as usize, "payload too large for Zstd frame");
    let mut out = Vec::with_capacity(input.len() + 16);
    out.extend_from_slice(&ZSTD_MAGIC);

    // Frame Header Descriptor:
    // - Single_Segment_Flag = 1 (bit 5 -> 0x20) so no Window_Descriptor byte is needed.
    // - Frame_Content_Size_Flag depends on length:
    //   0 -> 1 byte FCS (0..=255)
    //   1 -> 2 bytes FCS (256..=65791, stored as len - 256)
    //   2 -> 4 bytes FCS
    if input.len() <= 255 {
        out.push(0x20);
        out.push(input.len() as u8);
    } else if input.len() <= 65_791 {
        out.push(0x60);
        out.extend_from_slice(&((input.len() - 256) as u16).to_le_bytes());
    } else {
        out.push(0xa0);
        out.extend_from_slice(&(input.len() as u32).to_le_bytes());
    }

    if input.is_empty() {
        // Empty last Raw block: Last_Block=1, Block_Type=0 (Raw), Block_Size=0.
        out.extend_from_slice(&[0x01, 0x00, 0x00]);
        return Ok(out);
    }

    let chunks: Vec<&[u8]> = input.chunks(MAX_RAW_BLOCK).collect();
    for (idx, chunk) in chunks.iter().enumerate() {
        let last = idx + 1 == chunks.len();
        let is_rle = chunk.len() >= 4 && chunk.iter().all(|&b| b == chunk[0]);
        let block_type: u32 = if is_rle { 1 } else { 0 };
        let header = ((chunk.len() as u32) << 3) | (block_type << 1) | u32::from(last);
        out.extend_from_slice(&header.to_le_bytes()[..3]);
        if is_rle {
            out.push(chunk[0]);
        } else {
            out.extend_from_slice(chunk);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_small_medium_and_rle_frames() {
        for payload in [
            Vec::new(),
            vec![0u8; 96],
            (0..96u8).collect::<Vec<_>>(),
            (0..384usize).map(|i| (i * 17) as u8).collect::<Vec<_>>(),
            vec![0x5a; 4096],
        ] {
            let framed = compress_frame(&payload).unwrap();
            let decoded = decompress_bounded(&framed, 65536).unwrap();
            assert_eq!(decoded, payload);
        }
    }

    #[test]
    fn enforces_decompression_bound() {
        let framed = compress_frame(&vec![7u8; 1024]).unwrap();
        assert!(decompress_bounded(&framed, 512).is_err());
    }
}
