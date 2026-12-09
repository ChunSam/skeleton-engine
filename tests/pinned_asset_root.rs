//! A root pinned with `asset_path::set_asset_root` is the **only** place relative assets come
//! from — not the working directory, even when the working directory holds a file of the same
//! name. Three paths used to leak to the working directory:
//!
//! - a miss under the pinned root returned the bare relative path, which the read then found in
//!   the working directory;
//! - an image's cache key canonicalized a working-directory copy into an absolute path, which
//!   resolution then passed straight through — whether or not the root also held the file;
//! - `DataTable::save` wrote the bare relative path, so edits to a table loaded from the root
//!   landed in the working directory and the next load read the untouched original.
//!
//! **This is deliberately the only test in this file.** The asset root and the working directory
//! are both process-global; each integration-test file is its own process, so one test here can
//! set them without racing anything. Do not add a second test to this file.

use std::fs;
use std::path::Path;

use engine::{asset_path, AssetLoadState, AssetServer, DataTable};

fn png(w: u32, h: u32) -> Vec<u8> {
    let img = image::RgbaImage::from_pixel(w, h, image::Rgba([10, 20, 30, 255]));
    let mut out = Vec::new();
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .unwrap();
    out
}

fn write(dir: &Path, rel: &str, bytes: &[u8]) {
    let p = dir.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, bytes).unwrap();
}

#[test]
fn a_pinned_asset_root_never_reads_or_writes_the_working_directory() {
    let base = std::env::temp_dir().join(format!("engine-pinned-root-{}", std::process::id()));
    let cwd = base.join("cwd");
    let root = base.join("root");
    let table = "[(name: \"sword\", cost: 10)]";
    write(&cwd, "items.ron", table.as_bytes());
    write(&root, "items.ron", table.as_bytes());
    write(&cwd, "only_in_cwd.ron", table.as_bytes());
    write(&cwd, "assets/hero.png", &png(1, 1));
    write(&root, "assets/hero.png", &png(4, 3));
    write(&cwd, "assets/only_in_cwd.png", &png(2, 2));

    let repo = std::env::current_dir().unwrap();
    std::env::set_current_dir(&cwd).unwrap();
    asset_path::set_asset_root(&root);

    // 1. A miss under the pinned root stays a miss.
    let leaked = DataTable::load("only_in_cwd.ron").is_ok();

    // 2. The image comes from the root, though the cwd holds a same-named file.
    let mut server = AssetServer::new();
    let hero = server.load_image("assets/hero.png");
    let hero_state = server.load_state(&hero);
    let hero_size = server.get_image(&hero).map(|i| (i.width, i.height));
    let stray = server.load_image("assets/only_in_cwd.png");
    let stray_failed = matches!(server.load_state(&stray), AssetLoadState::Failed(_));

    // 3. A table loaded from the root saves back to the root.
    let mut items = DataTable::load("items.ron").expect("load from the root");
    *items.get_mut(0, "cost").unwrap() = ron::Value::Number(ron::Number::from(99));
    items.save().expect("save");
    let root_after = fs::read_to_string(root.join("items.ron")).unwrap();
    let cwd_after = fs::read_to_string(cwd.join("items.ron")).unwrap();
    let reloaded = DataTable::load("items.ron").unwrap();

    asset_path::clear_asset_root();
    std::env::set_current_dir(&repo).unwrap();
    fs::remove_dir_all(&base).ok();

    assert!(
        !leaked,
        "a pinned-root miss must not read the working directory's copy"
    );
    assert_eq!(hero_state, AssetLoadState::Loaded);
    assert!(
        stray_failed,
        "an image only the working directory holds must not load under a pinned root"
    );
    assert_eq!(
        hero_size,
        Some((4, 3)),
        "the root's image, not the cwd's 1×1"
    );
    assert!(
        root_after.contains("99"),
        "the edit must land in the root: {root_after}"
    );
    assert_eq!(
        cwd_after, table,
        "the working-directory copy must be untouched"
    );
    assert_eq!(
        reloaded.get(0, "cost"),
        Some(&ron::Value::Number(ron::Number::from(99))),
        "the next load must see the saved edit"
    );
}
