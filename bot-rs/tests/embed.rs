//! Port of `bot/test/embed.test.ts`: the embed widget (the bridge while the Devvit API waits for
//! approval), on real copies taken on 18 Nov 2026 (the Node file's fixtures). Plain tests: no
//! recording.

use app::newsfeeds::{js, parse_embed_listing, parse_embed_thread};
use app::reddit::from_listing;
use regex::Regex;

fn read(name: &str) -> String {
    std::fs::read_to_string(format!("../bot/test/fixtures/{name}")).expect("the Node fixture")
}

const NOW: i64 = 1_795_000_000;

#[test]
fn a_weeks_listing_posts_in_order_images_for_the_meme_pool() {
    let posts = parse_embed_listing(&read("embed-week.txt"), NOW);
    assert!(posts.len() > 80, "{}", posts.len());
    assert_eq!(posts.iter().map(|p| p.rank).collect::<Vec<_>>(), (1..=posts.len() as i64).collect::<Vec<_>>());
    let id = Regex::new(r"^t3_\w+$").unwrap();
    let link = Regex::new(r"^https://www\.reddit\.com/r/ProgrammerHumor/comments/").unwrap();
    let raw = Regex::new(r"&(amp|quot|#[0-9]+);|<\w").unwrap();
    for p in &posts {
        assert!(id.is_match(&p.id), "{}", p.id);
        assert!(link.is_match(&p.link), "{}", p.link);
        assert!(!raw.is_match(&p.title), "{}", p.title);
        assert_eq!(p.created, NOW);
    }
    let memes = from_listing(&posts);
    assert!(memes.len() > 60, "{}", memes.len());
    let image = Regex::new(r"^https://i\.redd\.it/\w+\.(png|jpe?g|gif|webp)$").unwrap();
    for m in &memes {
        assert!(image.is_match(&m.image), "{}", m.image);
    }
}

#[test]
fn a_days_listing_text_posts_have_no_target() {
    let posts = parse_embed_listing(&read("embed-day.txt"), NOW);
    assert_eq!(posts.len(), 25);
    assert!(posts.iter().any(|p| p.url.is_empty()));
}

#[test]
fn a_thread_comments_as_text_with_their_age() {
    let t = parse_embed_thread(&read("embed-thread.txt"), NOW);
    assert!(t.post.is_none());
    assert!(t.comments.len() > 20, "{}", t.comments.len());
    let tag = Regex::new(r"<\w").unwrap();
    assert!(t.comments.iter().all(|c| js::len(c) > 0 && !tag.is_match(c)));
    assert!(t.times.unwrap().iter().all(|at| *at > NOW - 30 * 86_400 && *at <= NOW));
}

#[test]
fn anything_else_is_no_posts_not_a_crash() {
    assert_eq!(parse_embed_listing("<html>blocked</html>", NOW), vec![]);
    assert_eq!(parse_embed_thread("", NOW).comments, Vec::<String>::new());
}
