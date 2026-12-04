use laravel::model::model;

/// Table `voice_clips` (INVENTORY §3.1).
#[model(table = "voice_clips")]
pub struct VoiceClip {
    #[key]
    pub key: String,
    pub voice: String,
    pub text: String,
    pub audio: Vec<u8>,
    pub engine: String,
    #[column("created_at")]
    pub created: i64,
}
