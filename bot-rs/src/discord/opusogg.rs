//! Mono 16-bit PCM to Ogg Opus (RFC 7845): a port of the Node bot's `opusogg.ts`. 20 ms frames,
//! an OpusHead page, an OpusTags page, then a second of audio per page.
use opus2::{Application, Bitrate, Channels, Encoder};

const PRE_SKIP: u16 = 312;
const PACKETS_PER_PAGE: usize = 50;

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0u32;
    for &b in bytes {
        crc ^= u32::from(b) << 24;
        for _ in 0..8 {
            crc = if crc & 0x8000_0000 != 0 { (crc << 1) ^ 0x04c1_1db7 } else { crc << 1 };
        }
    }
    crc
}

fn page(packets: &[Vec<u8>], granule: u64, sequence: u32, flags: u8) -> Vec<u8> {
    let mut lacing = Vec::new();
    for p in packets {
        let mut n = p.len();
        loop {
            lacing.push(n.min(255) as u8);
            if n < 255 {
                break;
            }
            n -= 255;
        }
    }
    let mut out = Vec::with_capacity(27 + lacing.len() + packets.iter().map(Vec::len).sum::<usize>());
    out.extend_from_slice(b"OggS");
    out.push(0);
    out.push(flags);
    out.extend_from_slice(&granule.to_le_bytes());
    out.extend_from_slice(&1u32.to_le_bytes());
    out.extend_from_slice(&sequence.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.push(lacing.len() as u8);
    out.extend_from_slice(&lacing);
    for p in packets {
        out.extend_from_slice(p);
    }
    let crc = crc32(&out);
    out[22..26].copy_from_slice(&crc.to_le_bytes());
    out
}

pub fn encode_ogg_opus(pcm: &[i16], rate: u32) -> laravel::Result<Vec<u8>> {
    let mut encoder = Encoder::new(rate, Channels::Mono, Application::Voip)
        .map_err(|e| laravel::abort_with(500, format!("opus: {e}")))?;
    encoder.set_bitrate(Bitrate::Bits(32_000)).map_err(|e| laravel::abort_with(500, format!("opus: {e}")))?;
    let frame = (rate / 50) as usize;
    let mut packets = Vec::new();
    let mut buf = [0u8; 4000];
    for chunk in pcm.chunks(frame) {
        let mut padded = vec![0i16; frame];
        padded[..chunk.len()].copy_from_slice(chunk);
        let n = encoder.encode(&padded, &mut buf).map_err(|e| laravel::abort_with(500, format!("opus: {e}")))?;
        packets.push(buf[..n].to_vec());
    }

    let mut head = b"OpusHead".to_vec();
    head.extend_from_slice(&[1, 1]);
    head.extend_from_slice(&PRE_SKIP.to_le_bytes());
    head.extend_from_slice(&rate.to_le_bytes());
    head.extend_from_slice(&[0, 0, 0]);
    let vendor = b"meme-bot";
    let mut tags = b"OpusTags".to_vec();
    tags.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    tags.extend_from_slice(vendor);
    tags.extend_from_slice(&0u32.to_le_bytes());

    let mut out = page(&[head], 0, 0, 0x02);
    out.extend(page(&[tags], 0, 1, 0));
    let per_packet = 960u64; // 20 ms at 48 kHz, whatever the input rate
    let pages: Vec<_> = packets.chunks(PACKETS_PER_PAGE).collect();
    let mut granule = 0u64;
    for (i, group) in pages.iter().enumerate() {
        granule += per_packet * group.len() as u64;
        let last = i + 1 == pages.len();
        out.extend(page(group, granule, 2 + i as u32, if last { 0x04 } else { 0 }));
    }
    Ok(out)
}

/// A 1.5 s two-tone chime, 48 kHz mono.
pub fn chime() -> Vec<i16> {
    let rate = 48_000.0;
    (0..72_000)
        .map(|i| {
            let t = f64::from(i) / rate;
            let f = if t < 0.75 { 660.0 } else { 880.0 };
            let local = t % 0.75;
            let env = (8.0 * (0.75 - local)).min(40.0 * local).min(1.0);
            ((2.0 * std::f64::consts::PI * f * t).sin() * 9000.0 * env) as i16
        })
        .collect()
}
