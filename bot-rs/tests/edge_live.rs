//! Manual check, outside the suite (ignored): one line through the real Edge read-aloud endpoint,
//! written to a file, to prove the protocol port works today. Never uses Gemini.
//!
//! `cargo test --test edge_live -- --ignored --nocapture` (writes `target/edge_live.webm`).

use std::sync::Arc;

use app::clock::Clock;
use app::outbound::{Live, LiveWebSockets};
use app::tts::{LiveTts, SynthOptions, Tts};

#[tokio::test]
#[ignore = "talks to the real Edge endpoint"]
async fn one_line_through_the_real_edge_endpoint() {
    // no Gemini key: an Edge failure is reported as it is, never sent to the spare engine
    let tts = LiveTts::new(Clock::live(), Arc::new(Live::new()), Arc::new(LiveWebSockets), None);
    let speech = tts.synth("Labas, Koral. Game night starts now.", "en-US-BrianNeural", &SynthOptions::default()).await.expect("Edge gave audio");
    assert_eq!(&speech.audio[..4], [0x1a, 0x45, 0xdf, 0xa3], "WebM (EBML)");
    let pcm = app::opusogg::webm_to_pcm(&speech.audio, 24000).expect("decodes");
    let out = concat!(env!("CARGO_MANIFEST_DIR"), "/target/edge_live.webm");
    std::fs::write(out, &speech.audio).expect("written");
    println!("{} bytes of WebM Opus, {:.2} s of speech, written to {out}", speech.audio.len(), pcm.len() as f64 / 24000.0);
    let samples = tts.pcm("Ačiū, Pūki.", "lt-LT-OnaNeural").await.expect("Edge gave samples");
    println!("Lithuanian voice: {:.2} s of samples", samples.len() as f64 / 24000.0);
}
