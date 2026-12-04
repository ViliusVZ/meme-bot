//! Port of `opusogg.ts`: PCM to Ogg Opus, for the second speech engine (Gemini's speech comes back
//! as plain PCM), and Edge's WebM Opus back to PCM (a voicemail's samples). The encoder is libopus
//! (`opus2`, where Node used libopus compiled to WebAssembly); 20 ms frames, mono; the Ogg
//! container (RFC 7845) is written here: an OpusHead page, an OpusTags page, then the audio.

use std::io::Cursor;

use opus2::{Application, Bitrate, Channels, Decoder, Encoder};
use symphonia::core::formats::{FormatOptions, FormatReader};
use symphonia::core::io::MediaSourceStream;
use symphonia::default::formats::MkvReader;

/// The rates libopus takes as they are.
pub const RATES: [u32; 5] = [8000, 12000, 16000, 24000, 48000];
/// libopus's look-ahead, in 48 kHz samples.
const PRE_SKIP: u16 = 312;
/// A second of audio per page.
const PACKETS_PER_PAGE: usize = 50;

/// The encoder or decoder refused (Node: a defect from opusscript).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpusError(pub String);

impl std::fmt::Display for OpusError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "opus: {}", self.0)
    }
}

impl std::error::Error for OpusError {}

fn crc(bytes: &[u8]) -> u32 {
    static TABLE: std::sync::LazyLock<[u32; 256]> = std::sync::LazyLock::new(|| {
        std::array::from_fn(|i| {
            let mut r = (i as u32) << 24;
            for _ in 0..8 {
                r = if r & 0x8000_0000 != 0 { (r << 1) ^ 0x04c1_1db7 } else { r << 1 };
            }
            r
        })
    });
    bytes.iter().fold(0u32, |c, &x| (c << 8) ^ TABLE[(((c >> 24) ^ u32::from(x)) & 0xff) as usize])
}

/// One Ogg page holding whole packets.
fn page(packets: &[Vec<u8>], granule: i64, sequence: u32, flags: u8) -> Vec<u8> {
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
    out.extend_from_slice(&1u32.to_le_bytes()); // the stream's serial number
    out.extend_from_slice(&sequence.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.push(lacing.len() as u8);
    out.extend_from_slice(&lacing);
    for p in packets {
        out.extend_from_slice(p);
    }
    let sum = crc(&out);
    out[22..26].copy_from_slice(&sum.to_le_bytes());
    out
}

/// The two header packets.
fn headers(rate: u32) -> [Vec<u8>; 2] {
    let mut head = vec![0u8; 19];
    head[..8].copy_from_slice(b"OpusHead");
    head[8] = 1; // version
    head[9] = 1; // mono
    head[10..12].copy_from_slice(&PRE_SKIP.to_le_bytes());
    head[12..16].copy_from_slice(&rate.to_le_bytes());
    let vendor = b"meme-bot";
    let mut tags = vec![0u8; 8 + 4 + vendor.len() + 4];
    tags[..8].copy_from_slice(b"OpusTags");
    tags[8..12].copy_from_slice(&(vendor.len() as u32).to_le_bytes());
    tags[12..12 + vendor.len()].copy_from_slice(vendor);
    [head, tags]
}

fn err(e: impl std::fmt::Display) -> OpusError {
    OpusError(e.to_string())
}

/// Mono 16-bit PCM as 20 ms Opus packets (the last one padded with silence).
fn encode(pcm: &[i16], rate: u32) -> Result<Vec<Vec<u8>>, OpusError> {
    let mut encoder = Encoder::new(rate, Channels::Mono, Application::Voip).map_err(err)?;
    encoder.set_bitrate(Bitrate::Bits(32_000)).map_err(err)?;
    let frame = (rate / 50) as usize;
    let mut packets = Vec::new();
    let mut buf = vec![0u8; 4000];
    for chunk in pcm.chunks(frame) {
        let mut padded = vec![0i16; frame];
        padded[..chunk.len()].copy_from_slice(chunk);
        let n = encoder.encode(&padded, &mut buf).map_err(err)?;
        packets.push(buf[..n].to_vec());
    }
    Ok(packets)
}

/// Mono 16-bit PCM at `rate` as Ogg Opus.
///
/// # Errors
///
/// libopus refused (a rate it doesn't take).
pub fn encode_ogg_opus(pcm: &[i16], rate: u32) -> Result<Vec<u8>, OpusError> {
    Ok(ogg_of(&encode(pcm, rate)?, rate))
}

fn ogg_of(packets: &[Vec<u8>], rate: u32) -> Vec<u8> {
    let [head, tags] = headers(rate);
    let mut pages = vec![page(&[head], 0, 0, 0x02), page(&[tags], 0, 1, 0)];
    let mut i = 0;
    while i < packets.len() || i == 0 {
        let group = &packets[i.min(packets.len())..(i + PACKETS_PER_PAGE).min(packets.len())];
        let last = i + PACKETS_PER_PAGE >= packets.len();
        let granule = i64::from(PRE_SKIP) + 960 * (i + group.len()) as i64;
        let sequence = pages.len() as u32;
        pages.push(page(group, granule, sequence, if last { 0x04 } else { 0 }));
        i += PACKETS_PER_PAGE;
    }
    pages.concat()
}

/// 🎙️ Edge's WebM Opus as plain samples (mono, 16-bit, `rate`): its packets out of the WebM
/// container, each decoded by libopus. A container that stops making sense ends the samples there
/// (Node's demuxer `error` → done with what it had).
///
/// # Errors
///
/// libopus refused the rate.
pub fn webm_to_pcm(webm: &[u8], rate: u32) -> Result<Vec<i16>, OpusError> {
    let mut decoder = Decoder::new(rate, Channels::Mono).map_err(err)?;
    let mut out = Vec::new();
    let source = MediaSourceStream::new(Box::new(Cursor::new(webm.to_vec())), symphonia::core::io::MediaSourceStreamOptions::default());
    let Ok(mut reader) = MkvReader::try_new(source, &FormatOptions::default()) else { return Ok(out) };
    let mut buf = vec![0i16; 5760]; // 120 ms at 48 kHz, the longest Opus packet
    while let Ok(packet) = reader.next_packet() {
        match decoder.decode(&packet.data, &mut buf, false) {
            Ok(n) => out.extend_from_slice(&buf[..n]),
            Err(_) => break,
        }
    }
    Ok(out)
}

/// Ogg ("OggS") or WebM (EBML): which demuxer a clip needs.
#[must_use]
pub fn is_ogg(clip: &[u8]) -> bool {
    clip.starts_with(b"OggS")
}

/// Mono 16-bit samples and their rate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pcm {
    pub pcm: Vec<i16>,
    pub rate: u32,
}

/// What Gemini's speech gives back: raw 16-bit PCM (its mime type says the rate), or a WAV file.
/// `None` when it's neither, or at a rate libopus won't take.
#[must_use]
pub fn pcm_of(bytes: &[u8], mime_type: &str) -> Option<Pcm> {
    static RATE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| regex::Regex::new(r"rate=([0-9]+)").expect("a pattern"));
    let mut data: &[u8] = bytes;
    // Number("…") of digits; one too big for a u32 is no rate libopus takes either
    let mut rate: u64 = RATE.captures(mime_type).map_or(24000, |c| c[1].parse().unwrap_or(u64::MAX));
    let u16_at = |at: usize| bytes.get(at..at + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    let u32_at = |at: usize| bytes.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    if bytes.starts_with(b"RIFF") {
        let mut at = 12;
        data = &[];
        while at + 8 <= bytes.len() {
            let id = &bytes[at..at + 4];
            let size = u32_at(at + 4)? as usize;
            if id == b"fmt " {
                // plain PCM, mono, 16-bit only
                if u16_at(at + 8)? != 1 || u16_at(at + 10)? != 1 || u16_at(at + 22)? != 16 {
                    return None;
                }
                rate = u64::from(u32_at(at + 12)?);
            }
            if id == b"data" {
                data = &bytes[(at + 8).min(bytes.len())..(at + 8 + size).min(bytes.len())];
            }
            at += 8 + size + (size % 2);
        }
    }
    let rate = u32::try_from(rate).ok().filter(|r| RATES.contains(r))?;
    if data.is_empty() {
        return None;
    }
    let pcm = data.as_chunks::<2>().0.iter().map(|b| i16::from_le_bytes(*b)).collect();
    Some(Pcm { pcm, rate })
}
