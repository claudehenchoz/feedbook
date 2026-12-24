//! SQLite cache: schema, migrations, pruning and typed reads/writes.
//! All SQL lives here; callers never see statements or transactions.

use std::collections::HashSet;
use std::path::Path;
use chrono::{DateTime, Utc};
use rusqlite::{Connection, params};
use crate::error::AppError;
use crate::model::{Article, ProcessedImage};

/// Articles, images and cover icons older than this are pruned.
const TTL_SECS: i64 = 90 * 24 * 60 * 60;

/// Per-feed cap on cached articles (most recently fetched kept).
const MAX_ARTICLES_PER_FEED: i64 = 500;

// Dates are stored as RFC 3339 text; these two functions are the only encoding.
fn encode_date(d: &DateTime<Utc>) -> String {
    d.to_rfc3339()
}

fn decode_date(s: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s).ok().map(|dt| dt.with_timezone(&Utc))
}

/// Handle to the cache. Not `Send`: keep it on the task that opened it.
pub type Db = Connection;

/// Opens (creating if needed) the cache at `path` and applies schema migrations.
pub fn open_db(path: &Path) -> Result<Db, AppError> {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    let conn = Connection::open(path)?;
    conn.execute_batch(
        "PRAGMA journal_mode=WAL;
        PRAGMA synchronous=NORMAL;
        CREATE TABLE IF NOT EXISTS articles (
            id          INTEGER PRIMARY KEY AUTOINCREMENT,
            feed_url    TEXT    NOT NULL,
            article_url TEXT    NOT NULL,
            title       TEXT,
            author      TEXT,
            date_iso    TEXT,
            html        TEXT,
            fetched_at  INTEGER NOT NULL
        );
        CREATE UNIQUE INDEX IF NOT EXISTS idx_feed_article ON articles(feed_url, article_url);
        CREATE INDEX IF NOT EXISTS idx_fetched_at ON articles(fetched_at);
        CREATE TABLE IF NOT EXISTS images (
            url_sha1   TEXT    PRIMARY KEY,
            orig_url   TEXT    NOT NULL,
            filename   TEXT    NOT NULL,
            data       BLOB    NOT NULL,
            fetched_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_images_fetched_at ON images(fetched_at);
        CREATE TABLE IF NOT EXISTS covers (
            cache_key  TEXT    PRIMARY KEY,
            width      INTEGER NOT NULL DEFAULT 0,
            height     INTEGER NOT NULL DEFAULT 0,
            data       BLOB    NOT NULL,
            created_at INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS epub_fingerprints (
            feed_url    TEXT PRIMARY KEY,
            fingerprint TEXT NOT NULL,
            output_path TEXT NOT NULL,
            built_at    INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS feed_headers (
            feed_url      TEXT PRIMARY KEY,
            etag          TEXT,
            last_modified TEXT,
            feed_title    TEXT,
            feed_date     TEXT
        );",
    )?;
    // Migrations for existing installs — succeed on upgrade, ignored on fresh create
    let _ = conn.execute_batch("ALTER TABLE covers ADD COLUMN width  INTEGER NOT NULL DEFAULT 0");
    let _ = conn.execute_batch("ALTER TABLE covers ADD COLUMN height INTEGER NOT NULL DEFAULT 0");
    let _ = conn.execute_batch("ALTER TABLE feed_headers ADD COLUMN feed_link TEXT");
    // `covers` holds one small icon per feed. Rows of releases up to 0.3.1 (whole cover
    // canvases under other keys) are never read again and expire by age.
    Ok(conn)
}

/// A cover icon row as stored (raw RGBA bytes). Validation is
/// `model::CoverIcon`'s job.
pub struct CachedTemplate {
    pub width:  u32,
    pub height: u32,
    pub data:   Vec<u8>,
}

/// Deletes everything past its TTL (articles, images, cover icons) across
/// all feeds. Run once per process, before any feed is processed.
pub fn prune_expired(conn: &Connection) -> Result<(), AppError> {
    let cutoff = Utc::now().timestamp() - TTL_SECS;
    conn.execute("DELETE FROM articles WHERE fetched_at < ?1", params![cutoff])?;
    conn.execute("DELETE FROM images   WHERE fetched_at < ?1", params![cutoff])?;
    conn.execute("DELETE FROM covers   WHERE created_at < ?1", params![cutoff])?;
    Ok(())
}

/// Enforces the per-feed article cap, keeping the most recently fetched.
pub fn prune_feed(conn: &Connection, feed_url: &str) -> Result<(), AppError> {
    conn.execute(
        "DELETE FROM articles
         WHERE feed_url = ?1
           AND id NOT IN (
               SELECT id FROM articles
               WHERE feed_url = ?1
               ORDER BY fetched_at DESC
               LIMIT ?2
           )",
        params![feed_url, MAX_ARTICLES_PER_FEED],
    )?;
    Ok(())
}

pub fn get_cached_urls(conn: &Connection, feed_url: &str) -> Result<HashSet<String>, AppError> {
    let mut stmt =
        conn.prepare("SELECT article_url FROM articles WHERE feed_url = ?1")?;
    let urls = stmt
        .query_map(params![feed_url], |row| row.get(0))?
        .collect::<Result<HashSet<String>, _>>()?;
    Ok(urls)
}

/// Stores freshly scraped articles and their images in one transaction.
pub fn store_scraped(
    conn: &mut Connection,
    feed_url: &str,
    scraped: &[(Article, Vec<ProcessedImage>)],
) -> Result<(), AppError> {
    let tx = conn.transaction()?;
    for (article, images) in scraped {
        for img in images {
            insert_image(&tx, img)?;
        }
        insert_article(&tx, feed_url, article)?;
    }
    tx.commit()?;
    Ok(())
}

fn insert_article(
    conn: &Connection,
    feed_url: &str,
    article: &Article,
) -> Result<(), AppError> {
    let fetched_at = Utc::now().timestamp();
    conn.execute(
        "INSERT OR REPLACE INTO articles
             (feed_url, article_url, title, author, date_iso, html, fetched_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            feed_url,
            article.url,
            article.title,
            article.author,
            article.date.as_ref().map(encode_date),
            article.html,
            fetched_at,
        ],
    )?;
    Ok(())
}

pub fn load_articles(
    conn: &Connection,
    feed_url: &str,
    limit: Option<usize>,
) -> Result<Vec<Article>, AppError> {
    // SQLite treats a negative LIMIT as "no limit".
    let limit = limit.map_or(-1, |n| i64::try_from(n).unwrap_or(i64::MAX));
    let mut stmt = conn.prepare(
        "SELECT article_url, title, author, date_iso, html
         FROM articles WHERE feed_url = ?1
         ORDER BY COALESCE(date_iso, '') DESC LIMIT ?2",
    )?;
    let articles = stmt
        .query_map(params![feed_url, limit], |row| {
            let url: String = row.get(0)?;
            let title: Option<String> = row.get(1)?;
            let author: Option<String> = row.get(2)?;
            let date_iso: Option<String> = row.get(3)?;
            let html: Option<String> = row.get(4)?;
            let date = date_iso.as_deref().and_then(decode_date);
            Ok(Article { url, title, author, date, html })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    Ok(articles)
}

pub fn get_cached_image_sha1s(conn: &Connection) -> Result<HashSet<String>, AppError> {
    let mut stmt = conn.prepare("SELECT url_sha1 FROM images")?;
    let sha1s = stmt
        .query_map([], |row| row.get(0))?
        .collect::<Result<HashSet<String>, _>>()?;
    Ok(sha1s)
}

fn insert_image(conn: &Connection, img: &ProcessedImage) -> Result<(), AppError> {
    let fetched_at = Utc::now().timestamp();
    conn.execute(
        "INSERT OR IGNORE INTO images (url_sha1, orig_url, filename, data, fetched_at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![img.url_sha1, img.original_url, img.filename, img.data, fetched_at],
    )?;
    Ok(())
}

pub fn load_images(conn: &Connection, sha1s: &[String]) -> Result<Vec<ProcessedImage>, AppError> {
    if sha1s.is_empty() {
        return Ok(vec![]);
    }
    let placeholders = sha1s.iter().map(|_| "?").collect::<Vec<_>>().join(",");
    let sql = format!(
        "SELECT url_sha1, orig_url, filename, data FROM images WHERE url_sha1 IN ({})",
        placeholders
    );
    let mut stmt = conn.prepare(&sql)?;
    let params: Vec<&dyn rusqlite::ToSql> =
        sha1s.iter().map(|s| s as &dyn rusqlite::ToSql).collect();
    let images = stmt
        .query_map(params.as_slice(), |row| {
            Ok(ProcessedImage {
                url_sha1:     row.get(0)?,
                original_url: row.get(1)?,
                filename:     row.get(2)?,
                data:         row.get(3)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(images)
}

pub fn get_fingerprint(conn: &Connection, feed_url: &str) -> Result<Option<(String, String)>, AppError> {
    let mut stmt = conn.prepare(
        "SELECT fingerprint, output_path FROM epub_fingerprints WHERE feed_url = ?1",
    )?;
    let mut rows = stmt.query(params![feed_url])?;
    if let Some(row) = rows.next()? {
        return Ok(Some((row.get(0)?, row.get(1)?)));
    }
    Ok(None)
}

pub fn store_fingerprint(conn: &Connection, feed_url: &str, fingerprint: &str, output_path: &str) -> Result<(), AppError> {
    let built_at = Utc::now().timestamp();
    conn.execute(
        "INSERT OR REPLACE INTO epub_fingerprints (feed_url, fingerprint, output_path, built_at) VALUES (?1, ?2, ?3, ?4)",
        params![feed_url, fingerprint, output_path, built_at],
    )?;
    Ok(())
}

pub fn get_cached_cover(conn: &Connection, key: &str) -> Result<Option<CachedTemplate>, AppError> {
    let mut stmt = conn.prepare("SELECT width, height, data FROM covers WHERE cache_key = ?1")?;
    let mut rows = stmt.query(params![key])?;
    if let Some(row) = rows.next()? {
        let width:  u32     = row.get(0)?;
        let height: u32     = row.get(1)?;
        let data:   Vec<u8> = row.get(2)?;
        return Ok(Some(CachedTemplate { width, height, data }));
    }
    Ok(None)
}

pub fn store_cover(conn: &Connection, key: &str, width: u32, height: u32, data: &[u8]) -> Result<(), AppError> {
    let created_at = Utc::now().timestamp();
    conn.execute(
        "INSERT OR REPLACE INTO covers (cache_key, width, height, data, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![key, width, height, data, created_at],
    )?;
    Ok(())
}

pub struct FeedHeaders {
    pub etag:          Option<String>,
    pub last_modified: Option<String>,
    pub feed_title:    Option<String>,
    pub feed_date:     Option<DateTime<Utc>>,
    pub feed_link:     Option<String>,
}

pub fn get_feed_headers(conn: &Connection, feed_url: &str) -> Result<Option<FeedHeaders>, AppError> {
    let mut stmt = conn.prepare(
        "SELECT etag, last_modified, feed_title, feed_date, feed_link FROM feed_headers WHERE feed_url = ?1",
    )?;
    let mut rows = stmt.query(params![feed_url])?;
    if let Some(row) = rows.next()? {
        return Ok(Some(FeedHeaders {
            etag:          row.get(0)?,
            last_modified: row.get(1)?,
            feed_title:    row.get(2)?,
            feed_date:     row.get::<_, Option<String>>(3)?.as_deref().and_then(decode_date),
            feed_link:     row.get(4)?,
        }));
    }
    Ok(None)
}

pub fn store_feed_headers(conn: &Connection, feed_url: &str, h: &FeedHeaders) -> Result<(), AppError> {
    conn.execute(
        "INSERT OR REPLACE INTO feed_headers (feed_url, etag, last_modified, feed_title, feed_date, feed_link)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![feed_url, h.etag, h.last_modified, h.feed_title, h.feed_date.as_ref().map(encode_date), h.feed_link],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mem_db() -> Connection {
        open_db(Path::new(":memory:")).unwrap()
    }

    fn insert_article(conn: &Connection, feed_url: &str, article: &Article) -> Result<(), AppError> {
        super::insert_article(conn, feed_url, article)
    }

    fn insert_image(conn: &Connection, img: &ProcessedImage) -> Result<(), AppError> {
        super::insert_image(conn, img)
    }

    fn make_article(url: &str) -> Article {
        Article {
            url: url.to_string(),
            title: Some(format!("Title for {}", url)),
            author: Some("Author".to_string()),
            date: Some(chrono::DateTime::parse_from_rfc3339("2024-01-15T12:00:00Z")
                .unwrap()
                .with_timezone(&Utc)),
            html: Some("<p>body</p>".to_string()),
        }
    }

    fn make_image(sha1: &str, url: &str) -> ProcessedImage {
        ProcessedImage {
            url_sha1: sha1.to_string(),
            original_url: url.to_string(),
            filename: format!("images/{}.jpeg", sha1),
            data: vec![0xFFu8, 0xD8, 0xFF], // minimal JPEG header bytes
        }
    }

    #[test]
    fn open_db_creates_tables() {
        let conn = mem_db();
        // Verify all tables exist by counting rows (would fail if tables are missing)
        let articles: i64 = conn
            .query_row("SELECT COUNT(*) FROM articles", [], |r| r.get(0))
            .unwrap();
        let images: i64 = conn
            .query_row("SELECT COUNT(*) FROM images", [], |r| r.get(0))
            .unwrap();
        let covers: i64 = conn
            .query_row("SELECT COUNT(*) FROM covers", [], |r| r.get(0))
            .unwrap();
        let fingerprints: i64 = conn
            .query_row("SELECT COUNT(*) FROM epub_fingerprints", [], |r| r.get(0))
            .unwrap();
        assert_eq!(articles, 0);
        assert_eq!(images, 0);
        assert_eq!(covers, 0);
        assert_eq!(fingerprints, 0);
    }

    #[test]
    fn insert_and_get_cached_urls() {
        let conn = mem_db();
        let feed = "https://example.com/feed";
        let article = make_article("https://example.com/a1");
        insert_article(&conn, feed, &article).unwrap();
        let urls = get_cached_urls(&conn, feed).unwrap();
        assert!(urls.contains("https://example.com/a1"));
        assert_eq!(urls.len(), 1);
    }

    #[test]
    fn get_cached_urls_only_for_feed() {
        let conn = mem_db();
        insert_article(&conn, "https://feed-a.com/", &make_article("https://feed-a.com/a1")).unwrap();
        insert_article(&conn, "https://feed-b.com/", &make_article("https://feed-b.com/b1")).unwrap();
        let urls_a = get_cached_urls(&conn, "https://feed-a.com/").unwrap();
        assert!(urls_a.contains("https://feed-a.com/a1"));
        assert!(!urls_a.contains("https://feed-b.com/b1"));
    }

    #[test]
    fn load_articles_empty() {
        let conn = mem_db();
        let articles = load_articles(&conn, "https://example.com/feed", None).unwrap();
        assert!(articles.is_empty());
    }

    #[test]
    fn load_articles_with_limit() {
        let conn = mem_db();
        let feed = "https://example.com/feed";
        for i in 0..5 {
            insert_article(&conn, feed, &make_article(&format!("https://example.com/{}", i))).unwrap();
        }
        let articles = load_articles(&conn, feed, Some(3)).unwrap();
        assert_eq!(articles.len(), 3);
    }

    #[test]
    fn load_articles_ordered_by_date_desc() {
        let conn = mem_db();
        let feed = "https://example.com/feed";
        let mut older = make_article("https://example.com/older");
        older.date = Some(chrono::DateTime::parse_from_rfc3339("2024-01-01T00:00:00Z")
            .unwrap().with_timezone(&Utc));
        let mut newer = make_article("https://example.com/newer");
        newer.date = Some(chrono::DateTime::parse_from_rfc3339("2024-06-01T00:00:00Z")
            .unwrap().with_timezone(&Utc));
        insert_article(&conn, feed, &older).unwrap();
        insert_article(&conn, feed, &newer).unwrap();
        let articles = load_articles(&conn, feed, None).unwrap();
        assert_eq!(articles[0].url, "https://example.com/newer");
        assert_eq!(articles[1].url, "https://example.com/older");
    }

    #[test]
    fn insert_or_replace_updates_title() {
        let conn = mem_db();
        let feed = "https://example.com/feed";
        let mut article = make_article("https://example.com/a1");
        article.title = Some("Original".to_string());
        insert_article(&conn, feed, &article).unwrap();
        article.title = Some("Updated".to_string());
        insert_article(&conn, feed, &article).unwrap();
        let articles = load_articles(&conn, feed, None).unwrap();
        assert_eq!(articles.len(), 1);
        assert_eq!(articles[0].title.as_deref(), Some("Updated"));
    }

    #[test]
    fn prune_by_count_keeps_500() {
        let conn = mem_db();
        let feed = "https://example.com/feed";
        for i in 0..505usize {
            insert_article(&conn, feed, &make_article(&format!("https://example.com/{}", i))).unwrap();
        }
        prune_feed(&conn, feed).unwrap();
        let articles = load_articles(&conn, feed, None).unwrap();
        assert_eq!(articles.len(), 500);
    }

    #[test]
    fn prune_by_age_removes_old() {
        let conn = mem_db();
        let feed = "https://example.com/feed";
        let url = "https://example.com/old";
        insert_article(&conn, feed, &make_article(url)).unwrap();
        // Backdate the article so it appears >90 days old
        conn.execute("UPDATE articles SET fetched_at = 0 WHERE article_url = ?1", params![url]).unwrap();
        prune_expired(&conn).unwrap();
        let urls = get_cached_urls(&conn, feed).unwrap();
        assert!(!urls.contains(url));
    }

    #[test]
    fn prune_covers_by_age() {
        let conn = mem_db();
        store_cover(&conn, "old-cover", 1, 1, b"\0\0\0\0").unwrap();
        conn.execute("UPDATE covers SET created_at = 0 WHERE cache_key = 'old-cover'", []).unwrap();
        prune_expired(&conn).unwrap();
        let result = get_cached_cover(&conn, "old-cover").unwrap();
        assert!(result.is_none());
    }

    #[test]
    fn insert_and_load_images() {
        let conn = mem_db();
        let img1 = make_image("aaa111", "https://example.com/img1.jpg");
        let img2 = make_image("bbb222", "https://example.com/img2.jpg");
        insert_image(&conn, &img1).unwrap();
        insert_image(&conn, &img2).unwrap();
        let sha1s = vec!["aaa111".to_string(), "bbb222".to_string()];
        let loaded = load_images(&conn, &sha1s).unwrap();
        assert_eq!(loaded.len(), 2);
    }

    #[test]
    fn insert_image_ignores_duplicate() {
        let conn = mem_db();
        let img = make_image("abc123", "https://example.com/img.jpg");
        insert_image(&conn, &img).unwrap();
        insert_image(&conn, &img).unwrap(); // second insert should be no-op
        let sha1s = vec!["abc123".to_string()];
        let loaded = load_images(&conn, &sha1s).unwrap();
        assert_eq!(loaded.len(), 1);
    }

    #[test]
    fn prune_images_by_age() {
        let conn = mem_db();
        let img = make_image("old123", "https://example.com/old.jpg");
        insert_image(&conn, &img).unwrap();
        conn.execute("UPDATE images SET fetched_at = 0 WHERE url_sha1 = 'old123'", []).unwrap();
        prune_expired(&conn).unwrap();
        let sha1s = get_cached_image_sha1s(&conn).unwrap();
        assert!(!sha1s.contains("old123"));
    }

    #[test]
    fn get_cached_image_sha1s_returns_all() {
        let conn = mem_db();
        insert_image(&conn, &make_image("sha1a", "https://example.com/a.jpg")).unwrap();
        insert_image(&conn, &make_image("sha1b", "https://example.com/b.jpg")).unwrap();
        let sha1s = get_cached_image_sha1s(&conn).unwrap();
        assert!(sha1s.contains("sha1a"));
        assert!(sha1s.contains("sha1b"));
        assert_eq!(sha1s.len(), 2);
    }

    #[test]
    fn store_and_get_cover() {
        let conn = mem_db();
        let data = vec![0u8; 100 * 200 * 4];
        store_cover(&conn, "my-cover", 100, 200, &data).unwrap();
        let result = get_cached_cover(&conn, "my-cover").unwrap().unwrap();
        assert_eq!(result.width, 100);
        assert_eq!(result.height, 200);
        assert_eq!(result.data.len(), 100 * 200 * 4);
    }

    #[test]
    fn get_cover_missing_returns_none() {
        let conn = mem_db();
        let result = get_cached_cover(&conn, "nonexistent").unwrap();
        assert!(result.is_none());
    }

    #[test]
    fn store_and_get_fingerprint() {
        let conn = mem_db();
        store_fingerprint(&conn, "https://feed.example/", "abc123", "/out/feed.kepub.epub").unwrap();
        let result = get_fingerprint(&conn, "https://feed.example/").unwrap().unwrap();
        assert_eq!(result.0, "abc123");
        assert_eq!(result.1, "/out/feed.kepub.epub");
    }

    #[test]
    fn get_fingerprint_missing_returns_none() {
        let conn = mem_db();
        let result = get_fingerprint(&conn, "https://nonexistent.example/").unwrap();
        assert!(result.is_none());
    }

    #[test]
    fn store_fingerprint_overwrites() {
        let conn = mem_db();
        store_fingerprint(&conn, "https://feed.example/", "abc123", "/out/feed.kepub.epub").unwrap();
        store_fingerprint(&conn, "https://feed.example/", "def456", "/out/feed.kepub.epub").unwrap();
        let result = get_fingerprint(&conn, "https://feed.example/").unwrap().unwrap();
        assert_eq!(result.0, "def456");
    }

    #[test]
    fn load_images_empty_sha1s_returns_empty() {
        let conn = mem_db();
        let result = load_images(&conn, &[]).unwrap();
        assert!(result.is_empty());
    }

    #[test]
    fn store_and_get_feed_headers() {
        let conn = mem_db();
        let h = FeedHeaders {
            etag:          Some("\"abc123\"".to_string()),
            last_modified: Some("Mon, 01 Jan 2024 00:00:00 GMT".to_string()),
            feed_title:    Some("My Feed".to_string()),
            feed_date:     decode_date("2024-01-01T00:00:00Z"),
            feed_link:     Some("https://example.com/".to_string()),
        };
        store_feed_headers(&conn, "https://example.com/feed", &h).unwrap();
        let result = get_feed_headers(&conn, "https://example.com/feed").unwrap().unwrap();
        assert_eq!(result.etag.as_deref(), Some("\"abc123\""));
        assert_eq!(result.last_modified.as_deref(), Some("Mon, 01 Jan 2024 00:00:00 GMT"));
        assert_eq!(result.feed_title.as_deref(), Some("My Feed"));
        assert_eq!(result.feed_date, decode_date("2024-01-01T00:00:00Z"));
        assert!(result.feed_date.is_some());
        assert_eq!(result.feed_link.as_deref(), Some("https://example.com/"));
    }

    #[test]
    fn get_feed_headers_missing_returns_none() {
        let conn = mem_db();
        let result = get_feed_headers(&conn, "https://nonexistent.example/").unwrap();
        assert!(result.is_none());
    }

    #[test]
    fn store_feed_headers_overwrites() {
        let conn = mem_db();
        let feed = "https://example.com/feed";
        store_feed_headers(&conn, feed, &FeedHeaders {
            etag: Some("\"v1\"".to_string()), last_modified: None,
            feed_title: Some("Old Title".to_string()), feed_date: None, feed_link: None,
        }).unwrap();
        store_feed_headers(&conn, feed, &FeedHeaders {
            etag: Some("\"v2\"".to_string()), last_modified: None,
            feed_title: Some("New Title".to_string()), feed_date: None, feed_link: None,
        }).unwrap();
        let result = get_feed_headers(&conn, feed).unwrap().unwrap();
        assert_eq!(result.etag.as_deref(), Some("\"v2\""));
        assert_eq!(result.feed_title.as_deref(), Some("New Title"));
    }

    #[test]
    fn store_feed_headers_nullable_fields() {
        let conn = mem_db();
        store_feed_headers(&conn, "https://example.com/feed", &FeedHeaders {
            etag: None, last_modified: None, feed_title: None, feed_date: None, feed_link: None,
        }).unwrap();
        let result = get_feed_headers(&conn, "https://example.com/feed").unwrap().unwrap();
        assert!(result.etag.is_none());
        assert!(result.last_modified.is_none());
    }

    #[test]
    fn prune_expired_keeps_fresh_rows() {
        let conn = mem_db();
        let feed = "https://example.com/feed";
        insert_article(&conn, feed, &make_article("https://example.com/fresh")).unwrap();
        insert_image(&conn, &make_image("fresh1", "https://example.com/f.jpg")).unwrap();
        store_cover(&conn, "fresh-cover", 1, 1, b"\0\0\0\0").unwrap();
        prune_expired(&conn).unwrap();
        assert_eq!(get_cached_urls(&conn, feed).unwrap().len(), 1);
        assert!(get_cached_image_sha1s(&conn).unwrap().contains("fresh1"));
        assert!(get_cached_cover(&conn, "fresh-cover").unwrap().is_some());
    }

    #[test]
    fn prune_feed_only_touches_that_feed() {
        let conn = mem_db();
        for i in 0..505usize {
            insert_article(&conn, "https://a.example/", &make_article(&format!("https://a.example/{i}"))).unwrap();
        }
        insert_article(&conn, "https://b.example/", &make_article("https://b.example/1")).unwrap();
        prune_feed(&conn, "https://a.example/").unwrap();
        assert_eq!(load_articles(&conn, "https://a.example/", None).unwrap().len(), 500);
        assert_eq!(load_articles(&conn, "https://b.example/", None).unwrap().len(), 1);
    }

    #[test]
    fn store_scraped_writes_articles_and_images() {
        let mut conn = mem_db();
        let feed = "https://example.com/feed";
        let scraped = vec![(
            make_article("https://example.com/a1"),
            vec![make_image("img1", "https://example.com/1.jpg")],
        )];
        store_scraped(&mut conn, feed, &scraped).unwrap();
        assert!(get_cached_urls(&conn, feed).unwrap().contains("https://example.com/a1"));
        assert_eq!(load_images(&conn, &["img1".to_string()]).unwrap().len(), 1);
    }

    /// Data compatibility: a cache created by an old release (covers without
    /// width/height, feed_headers without feed_link) opens and works.
    #[test]
    fn open_db_migrates_legacy_schema() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("legacy.sql");
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE covers (cache_key TEXT PRIMARY KEY, data BLOB NOT NULL, created_at INTEGER NOT NULL);
                 CREATE TABLE feed_headers (feed_url TEXT PRIMARY KEY, etag TEXT, last_modified TEXT,
                                            feed_title TEXT, feed_date TEXT);
                 INSERT INTO feed_headers (feed_url, etag) VALUES ('https://example.com/feed', '\"e1\"');",
            ).unwrap();
        }
        let conn = open_db(&path).unwrap();
        let headers = get_feed_headers(&conn, "https://example.com/feed").unwrap().unwrap();
        assert_eq!(headers.etag.as_deref(), Some("\"e1\""));
        assert!(headers.feed_link.is_none());
        store_cover(&conn, "k", 2, 3, b"rgba").unwrap();
        let cover = get_cached_cover(&conn, "k").unwrap().unwrap();
        assert_eq!((cover.width, cover.height), (2, 3));
    }
}
