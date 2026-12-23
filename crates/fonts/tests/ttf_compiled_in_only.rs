//! In a process of its own: the switch holds for the whole process.

use cadcraft_fonts::{CRAFT_FONTS, ttf};

#[test]
fn no_font_folder_is_looked_at() {
    let dir = std::env::temp_dir().join(format!("cadcraft-compiled-in-only-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("make a folder");
    std::fs::write(dir.join("OnlyInThisFolder.ttf"), b"").expect("write a file");
    let has = || ttf::installed().iter().any(|f| f.name == "OnlyInThisFolder.ttf");
    ttf::set_font_dirs(&[dir.to_string_lossy()]);
    let before = has();
    ttf::use_compiled_in_only();
    ttf::rescan();
    let after = has();
    let count = ttf::installed().len();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(before);
    assert!(!after);
    assert_eq!(count, CRAFT_FONTS.len());
}
