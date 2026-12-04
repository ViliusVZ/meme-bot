//! Port of `bot/test/migrations.test.ts` (in progress), and the check that the Drizzle SQL the
//! adoption migration compiles in is the Node bot's, byte for byte.

use std::path::Path;

#[test]
fn the_drizzle_copies_are_the_node_bots() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let node = root.join("../bot/drizzle");
    if !node.exists() {
        return; // the image build has bot-rs/ only
    }
    let mut names: Vec<String> = std::fs::read_dir(&node)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.path().join("migration.sql").exists())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    let ours: Vec<&str> = app::db::DRIZZLE.iter().map(|(n, _)| *n).collect();
    assert_eq!(ours, names, "bot-rs/database/drizzle must list the same migrations as bot/drizzle");
    for (name, sql) in app::db::DRIZZLE {
        let theirs = std::fs::read_to_string(node.join(name).join("migration.sql")).unwrap();
        assert_eq!(*sql, theirs, "{name} differs from bot/drizzle");
    }
}

/// The hashes in `drizzle.__drizzle_migrations` on the bot's databases (read from the dev
/// database, 4 Dec 2026): a copy whose bytes changed (line endings!) would run again there.
#[test]
fn the_copies_hash_as_the_journal_has_them() {
    use sha2::{Digest, Sha256};
    let journal = [
        "dc71b1387186501dbafa2a02fe6110a5894e4d9bb06dc5bcd96377fcd85a8039",
        "607ebbb5820cef14788b06d6be9663af6b611db35a09349693e415d1cb296146",
        "944d151100290f79644bfbcd61173ba62d769ff00516f29cbd5069d75c70e130",
        "708a12eb874813aa97b5956310938acf245eec01b74c3c3c8688a23832bb3a85",
        "cd33a476d94f0debe2245f0f6cd02f7dcc05b418d28c2295f68c0627d879d225",
        "a252610e623e758a08c8071eb4a7a04332d87797c536ae188431329802b19430",
        "e069a48798a20e5560803f1f66eb5f0397d1adc5227e314dd848fae38bbd4554",
        "ff19c800accfa555dd98df593ddcf1e5ce773e0e7fa12ef8baef7e49297f66a6",
        "076bbe8812c735a12be6528bc2ef03b85bd553d1bd91f18f59276f80e1b8155c",
        "098b39f4fb1da7cd583aaabdd11966b36168d38e48e2f744745b6a85a9cba966",
        "f79ec392fea55d5a88379e21a1d4b33e256a41d46a7f0e1174d05a21399f0df4",
        "83bb3a9cbdbf351a54bc85b1b438438785d33e14d25678325b530f10d3502195",
        "5238df12762d843bf48a941219360e2658a3c4b239e850cb13f49389591e32a1",
        "0135344c82be251a0e5d688e40de4566b6157b6542be37120b5675e60b7cbad4",
        "654254d2cddb92ff04c2b532015153c9fb0fa77ad962d54d8aa383180113112a",
        "717636fc3ee8b9f1ac61b7630c4638f7d4b39fe8578773eb7d4f1da7fc77b283",
        "a5b04555feee324af3700c37481126021b9dd8ffc023d036e507b0240f417592",
        "c1c6fd00d9c847ecd4ca74115a2a30dc8dd908ae180464bcd0c7066549a099d8",
        "596dbd6d9aa2716b306ccd93992933775e857057d594e96e980bf78273215bbb",
        "5ff2694d88fc4979c78284f4a7f612d76cd5ae64a320b1aa0ed7ab69e6d495f1",
        "625075cc036c94183003662002992bed32e1cf8b08a234b8c41332db10f9e474",
        "9d3556001d8075334524de8f52ad855ff457572b848921b026565f7ba5db5dd0",
    ];
    let ours: Vec<String> = app::db::DRIZZLE.iter().map(|(_, sql)| hex::encode(Sha256::digest(sql.as_bytes()))).collect();
    assert_eq!(ours, journal);
}
