//! An avatar's `.etag` file counts toward the avatar budget.

use std::fs;

use lycoris_store::{CacheDb, Paths};

#[test]
fn an_avatars_etag_counts_toward_the_budget() {
    let root = tempfile::tempdir().unwrap();
    let db = CacheDb::open(&Paths::under(root.path())).unwrap();
    let dir = db.avatar_dir().to_owned();
    fs::create_dir_all(&dir).unwrap();
    let image = dir.join("only.img");
    fs::write(&image, vec![b'p'; 100]).unwrap();
    fs::write(image.with_extension("etag"), "\"e\"").unwrap();

    // 100 bytes of image fit in 101; with its 3-byte ETag (103) the pair does not.
    assert_eq!(
        db.evict_avatars(103).unwrap(),
        0,
        "exactly at the budget stays"
    );
    assert_eq!(db.evict_avatars(101).unwrap(), 1);
    assert!(!image.exists() && !image.with_extension("etag").exists());
}
