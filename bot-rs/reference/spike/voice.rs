use std::sync::{Arc, RwLock};
use std::time::Duration;

use songbird::Songbird;
use songbird::input::Input;
use songbird::tracks::PlayMode;

/// The bot's place in voice. The gateway attaches songbird while it's connected.
#[derive(Default)]
pub struct Voice {
    songbird: RwLock<Option<Arc<Songbird>>>,
}

impl Voice {
    pub fn attach(&self, songbird: Option<Arc<Songbird>>) {
        *self.songbird.write().unwrap() = songbird;
    }

    fn songbird(&self) -> laravel::Result<Arc<Songbird>> {
        self.songbird.read().unwrap().clone().ok_or_else(|| laravel::abort_with(503, "the gateway isn't connected"))
    }

    /// Join `channel_id`, play one clip to its end, leave. Returns how it ended.
    pub async fn play_once(&self, guild_id: u64, channel_id: u64, clip: Vec<u8>) -> laravel::Result<String> {
        let songbird = self.songbird()?;
        let guild = std::num::NonZeroU64::new(guild_id).expect("guild id");
        let channel = std::num::NonZeroU64::new(channel_id).expect("channel id");
        let started = std::time::Instant::now();
        let call = songbird.join(guild, channel).await.map_err(|e| laravel::abort_with(502, format!("join: {e}")))?;
        let joined = started.elapsed();
        let track = call.lock().await.play_input(Input::from(clip));
        let mut ended = String::from("timed out");
        for _ in 0..200 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            match track.get_info().await {
                Ok(info) => match info.playing {
                    PlayMode::End | PlayMode::Stop => {
                        ended = format!("ended after {:?} of audio", info.play_time);
                        break;
                    }
                    PlayMode::Errored(e) => {
                        ended = format!("errored: {e}");
                        break;
                    }
                    _ => {}
                },
                Err(e) => {
                    ended = format!("track gone: {e}");
                    break;
                }
            }
        }
        songbird.remove(guild).await.map_err(|e| laravel::abort_with(502, format!("leave: {e}")))?;
        Ok(format!("joined in {joined:?}, {ended}, left; total {:?}", started.elapsed()))
    }

    pub async fn leave_all(&self, guild_id: u64) {
        if let (Ok(songbird), Some(guild)) = (self.songbird(), std::num::NonZeroU64::new(guild_id)) {
            let _ = songbird.remove(guild).await;
        }
    }
}
