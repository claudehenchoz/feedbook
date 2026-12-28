//! Files on a Kobo's storage that belong to others: the firmware's cached cover
//! thumbnails, dropped so the home and sleep screens pick up the cover of a
//! rewritten EPUB (ADR-0014), and NickelMenu's entries for single feeds (ADR-0015).

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Where a Kobo mounts its user storage; also part of every book's content ID.
const ONBOARD: &str = "/mnt/onboard";

/// Entries for single feeds; the entry for all feeds is part of the install kit
/// (`nm/feedbook`) and stays the user's to edit.
const MENU_FILE: &str = ".adds/nm/feedbook-feeds";

/// More would fill the screen, along with the entries of other tools.
const MAX_MENU_FEEDS: usize = 20;

/// Offers each of `feeds` (name, URL) in NickelMenu, which rereads its files
/// when they change. `launcher` is the script that takes feedbook's arguments.
/// Does nothing without NickelMenu.
pub fn write_feed_menu(launcher: &Path, feeds: &[(String, String)]) -> io::Result<()> {
    write_menu_under(Path::new(ONBOARD), launcher, feeds)
}

fn write_menu_under(root: &Path, launcher: &Path, feeds: &[(String, String)]) -> io::Result<()> {
    let path = root.join(MENU_FILE);
    if !path.parent().is_some_and(Path::is_dir) {
        return Ok(());
    }
    let menu = feed_menu(launcher, feeds);
    if fs::read_to_string(&path).is_ok_and(|current| current == menu) {
        return Ok(());
    }
    fs::write(path, menu)
}

/// A single feed needs no entry of its own.
fn feed_menu(launcher: &Path, feeds: &[(String, String)]) -> String {
    let mut menu = String::from("# Written by Feedbook from feedbook.toml; changes are overwritten.\n");
    if feeds.len() < 2 {
        return menu;
    }
    for (name, url) in feeds.iter().take(MAX_MENU_FEEDS) {
        menu += &format!(
            "menu_item :main :Update {} :cmd_spawn :quiet:/bin/sh {} --url {}\n",
            menu_label(name), shell_quote(&launcher.to_string_lossy()), shell_quote(url),
        );
    }
    menu
}

/// NickelMenu ends a label at the first colon and an entry at the line break.
fn menu_label(name: &str) -> String {
    let words: Vec<&str> = name.split(|c: char| c == ':' || c.is_whitespace()).filter(|w| !w.is_empty()).collect();
    let label = words.join(" ");
    match label.char_indices().nth(30) {
        Some((end, _)) => format!("{}…", label[..end].trim_end()),
        None => label,
    }
}

fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace(['\r', '\n'], "").replace('\'', r"'\''"))
}

pub fn on_device() -> bool {
    Path::new(ONBOARD).join(".kobo").is_dir()
}

/// Deletes the cached thumbnails of the book at `book` and returns how many
/// there were. Does nothing unless running on a Kobo. Nickel may still hold the
/// pictures in memory, see `nickel::drop_cached_covers`.
pub fn clear_cover_thumbnails(book: &Path) -> io::Result<usize> {
    if !on_device() {
        return Ok(0);
    }
    clear_thumbnails_under(Path::new(ONBOARD), book)
}

/// `root` is the user storage. Books outside it have no thumbnails there.
fn clear_thumbnails_under(root: &Path, book: &Path) -> io::Result<usize> {
    let cache = root.join(".kobo-images");
    if !cache.is_dir() {
        return Ok(0);
    }
    // `outfolder` may be relative, or reach the storage through a symlink.
    let book = book.canonicalize()?;
    let Ok(relative) = book.strip_prefix(root.canonicalize()?) else {
        return Ok(0);
    };
    let prefix = format!("{} - ", image_id(&relative.to_string_lossy()));

    // Files sit in `<shard>/<shard>/`. The shards are a hash of the image ID, but
    // there are few enough that looking in all of them beats relying on that hash.
    let mut removed = 0;
    for outer in subdirs(&cache)? {
        for inner in subdirs(&outer)? {
            for entry in fs::read_dir(inner)? {
                let entry = entry?;
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if !(name.starts_with(&prefix) && name.ends_with(".parsed")) {
                    continue;
                }
                match fs::remove_file(entry.path()) {
                    Ok(()) => removed += 1,
                    // The firmware is running too and may have been faster.
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e),
                }
            }
        }
    }
    Ok(removed)
}

/// The firmware's `ImageId` for a sideloaded book: its content ID with
/// separators replaced. `relative` is the book's path within the user storage.
fn image_id(relative: &str) -> String {
    format!("file://{ONBOARD}/{relative}").replace(['/', ' ', ':', '.'], "_")
}

fn subdirs(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut dirs = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            dirs.push(entry.path());
        }
    }
    Ok(dirs)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pairs as found in the `content` table of a Kobo (firmware 4.38).
    #[test]
    fn image_id_matches_firmware() {
        assert_eq!(
            image_id("_feedbook/hacker-news.kepub.epub"),
            "file____mnt_onboard__feedbook_hacker-news_kepub_epub"
        );
        assert_eq!(
            image_id("Cassian, John & Kreiner, Jamie/How to Focus_ A.kepub.epub"),
            "file____mnt_onboard_Cassian,_John_&_Kreiner,_Jamie_How_to_Focus__A_kepub_epub"
        );
    }

    fn touch(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, b"x").unwrap();
    }

    #[test]
    fn menu_has_an_entry_per_feed() {
        let feeds = [
            ("Hacker News: Newest".to_string(), "https://hnrss.org/newest?a=1&b='2".to_string()),
            ("A name that is far too long for a menu".to_string(), "https://b.example/feed".to_string()),
        ];
        let menu = feed_menu(Path::new("/x/run.sh"), &feeds);
        let lines: Vec<&str> = menu.lines().skip(1).collect();
        assert_eq!(lines, [
            r"menu_item :main :Update Hacker News Newest :cmd_spawn :quiet:/bin/sh '/x/run.sh' --url 'https://hnrss.org/newest?a=1&b='\''2'",
            "menu_item :main :Update A name that is far too long fo… :cmd_spawn :quiet:/bin/sh '/x/run.sh' --url 'https://b.example/feed'",
        ]);
        assert_eq!(feed_menu(Path::new("/x/run.sh"), &feeds[..1]).lines().count(), 1);
    }

    #[test]
    fn menu_is_written_only_next_to_nickelmenu() {
        let dir = tempfile::tempdir().unwrap();
        let feeds = [("a".to_string(), "u".to_string()), ("b".to_string(), "v".to_string())];
        write_menu_under(dir.path(), Path::new("run.sh"), &feeds).unwrap();
        assert!(!dir.path().join(".adds").exists());
        fs::create_dir_all(dir.path().join(".adds/nm")).unwrap();
        write_menu_under(dir.path(), Path::new("run.sh"), &feeds).unwrap();
        assert_eq!(fs::read_to_string(dir.path().join(MENU_FILE)).unwrap().lines().count(), 3);
    }

    #[test]
    fn clears_only_the_thumbnails_of_the_book() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let book = root.join("_feedbook/news.kepub.epub");
        touch(&book);
        let shard = root.join(".kobo-images/82/134");
        let own = ["N3_FULL", "N3_LIBRARY_FULL", "N3_LIBRARY_GRID"]
            .map(|kind| shard.join(format!("file____mnt_onboard__feedbook_news_kepub_epub - {kind}.parsed")));
        let others = [
            shard.join("file____mnt_onboard__feedbook_news_kepub_epub_kepub_epub - N3_FULL.parsed"),
            shard.join("file____mnt_onboard__feedbook_hacker-news_kepub_epub - N3_FULL.parsed"),
        ];
        own.iter().chain(&others).for_each(|p| touch(p));

        assert_eq!(clear_thumbnails_under(root, &book).unwrap(), 3);
        assert!(own.iter().all(|p| !p.exists()));
        assert!(others.iter().all(|p| p.exists()));
        assert!(book.exists());
        assert_eq!(clear_thumbnails_under(root, &book).unwrap(), 0);
    }

    #[test]
    fn ignores_books_outside_the_storage_and_a_missing_cache() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("onboard");
        let (inside, outside) = (root.join("a.epub"), dir.path().join("a.epub"));
        touch(&inside);
        touch(&outside);
        assert_eq!(clear_thumbnails_under(&root, &inside).unwrap(), 0);
        fs::create_dir(root.join(".kobo-images")).unwrap();
        assert_eq!(clear_thumbnails_under(&root, &outside).unwrap(), 0);
    }
}
