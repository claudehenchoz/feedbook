//! Kobo integration: drops the firmware's cached cover thumbnails of a book, so
//! the home and sleep screens pick up the cover of a rewritten EPUB (ADR-0014).

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Where a Kobo mounts its user storage; also part of every book's content ID.
const ONBOARD: &str = "/mnt/onboard";

/// Deletes the cached thumbnails of the book at `book` and returns how many
/// there were. Does nothing unless running on a Kobo.
pub fn clear_cover_thumbnails(book: &Path) -> io::Result<usize> {
    let root = Path::new(ONBOARD);
    if !root.join(".kobo").is_dir() {
        return Ok(0);
    }
    clear_thumbnails_under(root, book)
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
