//! Local mock site for end-to-end timing runs (see `scripts/bench-kobo.sh`).
//!
//! Serves `--feeds` RSS feeds of `--articles` articles with `--images` images
//! each, over plain HTTP/1.1, with a per-response latency and one shared
//! bandwidth budget to imitate an e-reader's Wi-Fi link. Content is generated
//! from a fixed seed, so runs are repeatable.
//!
//!   /feed/<f>.xml          RSS; ETag changes when the article window moves
//!   /a/<f>/<id>            article page (boilerplate + body + <img> tags)
//!   /r/<f>/<id>            302 → /a/<f>/<id>   (`--redirect-pct` of links)
//!   /img/<f>/<id>/<k>      image; the variant is picked from the path
//!   /  and /favicon.ico    homepage with an icon link, and the icon
//!   /_ctl/advance?n=<n>    publish n new articles in every feed
//!   /_ctl/stats            request counters
//!
//! Limits of the model: no TLS, no HTTP/2, no gzip (HTML is charged to the
//! bandwidth budget at a quarter of its size instead).

use std::io::{BufRead, BufReader, Cursor, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

struct Opts {
    port:         u16,
    feeds:        usize,
    articles:     usize,
    images:       usize,
    latency:      Duration,
    bytes_per_s:  u64,
    redirect_pct: u64,
}

impl Opts {
    fn parse() -> Self {
        let mut o = Opts {
            port: 8080, feeds: 5, articles: 20, images: 2,
            latency: Duration::from_millis(60), bytes_per_s: 2_000_000, redirect_pct: 10,
        };
        let args: Vec<String> = std::env::args().skip(1).collect();
        for pair in args.chunks(2) {
            let [key, value] = pair else { panic!("missing value for {}", pair[0]) };
            let n: u64 = value.parse().unwrap_or_else(|_| panic!("{key}: not a number: {value}"));
            match key.as_str() {
                "--port"         => o.port = n as u16,
                "--feeds"        => o.feeds = n as usize,
                "--articles"     => o.articles = n as usize,
                "--images"       => o.images = n as usize,
                "--latency-ms"   => o.latency = Duration::from_millis(n),
                "--bytes-per-s"  => o.bytes_per_s = n,
                "--redirect-pct" => o.redirect_pct = n,
                other => panic!("unknown option {other}"),
            }
        }
        o
    }
}

/// Deterministic pseudo-random stream (splitmix64).
struct Rng(u64);

impl Rng {
    fn seeded(parts: &[u64]) -> Self {
        let mut r = Rng(0x9E37_79B9_7F4A_7C15);
        for p in parts {
            r.0 ^= p.wrapping_mul(0xBF58_476D_1CE4_E5B9);
            r.next();
        }
        r
    }
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

const WORDS: &[&str] = &[
    "the", "of", "and", "to", "in", "that", "is", "for", "it", "as", "was", "with", "be", "by",
    "on", "not", "he", "this", "are", "or", "his", "from", "at", "which", "but", "have", "an",
    "had", "they", "you", "were", "their", "one", "all", "we", "can", "her", "has", "there",
    "been", "if", "more", "when", "will", "would", "who", "so", "no", "market", "government",
    "research", "software", "network", "energy", "company", "report", "system", "window",
    "language", "performance", "device", "reader", "library", "kernel", "battery", "screen",
    "update", "release", "people", "country", "history", "science", "problem", "question",
];

fn sentence(rng: &mut Rng, out: &mut String) {
    let n = 8 + rng.below(18);
    for i in 0..n {
        let w = WORDS[rng.below(WORDS.len() as u64) as usize];
        if i == 0 {
            out.push_str(&w[..1].to_uppercase());
            out.push_str(&w[1..]);
        } else {
            out.push(' ');
            out.push_str(w);
        }
    }
    out.push_str(". ");
}

fn title(rng: &mut Rng) -> String {
    let mut s = String::new();
    sentence(rng, &mut s);
    s.trim_end_matches(['.', ' ']).to_string()
}

/// A page shaped like a news article: head with scripts and styles, a link-heavy
/// header, sidebar and footer around the body, so extraction has real work to do.
fn article_page(f: usize, id: usize, images: usize) -> String {
    let mut rng = Rng::seeded(&[f as u64, id as u64]);
    let headline = title(&mut rng);
    let mut p = String::with_capacity(96 * 1024);
    p.push_str("<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\">");
    p.push_str(&format!("<title>{headline} - Bench Site {f}</title>"));
    p.push_str("<link rel=\"icon\" href=\"/favicon.ico\"><style>");
    for i in 0..300 {
        p.push_str(&format!(".c{i}{{margin:{}px;padding:{}px;color:#{:06x}}}", i % 13, i % 7, i * 5119 % 0xFFFFFF));
    }
    p.push_str("</style><script>var cfg={");
    for i in 0..900 {
        p.push_str(&format!("k{i}:\"{:016x}\",", rng.next()));
    }
    p.push_str("};</script></head><body><header><nav><ul>");
    for i in 0..60 {
        p.push_str(&format!("<li class=\"c{i}\"><a href=\"/section/{i}\">{}</a></li>", title(&mut rng)));
    }
    p.push_str("</ul></nav></header><div class=\"layout\"><main><article>");
    p.push_str(&format!("<h1>{headline}</h1><p class=\"byline\">By Staff Writer {}</p>", id % 17));
    let paragraphs = 14 + rng.below(14) as usize;
    for n in 0..paragraphs {
        if images > 0 && n < images * 3 && n % 3 == 1 {
            let k = n / 3;
            p.push_str(&format!(
                "<figure><img src=\"/img/{f}/{id}/{k}\" alt=\"{}\"><figcaption>{}</figcaption></figure>",
                title(&mut rng), title(&mut rng),
            ));
        }
        if n % 6 == 5 {
            p.push_str(&format!("<h2>{}</h2>", title(&mut rng)));
        }
        p.push_str("<p>");
        for s in 0..(3 + rng.below(5)) {
            if s == 1 && n % 4 == 0 {
                p.push_str(&format!("<a href=\"/a/{f}/{}\">{}</a> ", id + 1000, title(&mut rng)));
            }
            sentence(&mut rng, &mut p);
        }
        p.push_str("</p>");
    }
    p.push_str("</article></main><aside><h3>Most read</h3><ul>");
    for i in 0..40 {
        p.push_str(&format!("<li><a href=\"/a/{f}/{}\">{}</a></li>", 5000 + i, title(&mut rng)));
    }
    p.push_str("</ul></aside></div><footer><ul>");
    for i in 0..50 {
        p.push_str(&format!("<li><a href=\"/about/{i}\">{}</a></li>", title(&mut rng)));
    }
    p.push_str("</ul><script>window.__data=[");
    for _ in 0..1500 {
        p.push_str(&format!("{},", rng.next()));
    }
    p.push_str("];</script></footer></body></html>");
    p
}

fn feed_xml(f: usize, first_id: usize, count: usize, host: &str, redirect_pct: u64) -> String {
    let mut x = String::new();
    x.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?><rss version=\"2.0\"><channel>");
    x.push_str(&format!("<title>Bench Feed {f}</title><link>http://{host}/</link>"));
    x.push_str("<description>Generated feed</description>");
    for id in (first_id..first_id + count).rev() {
        let mut rng = Rng::seeded(&[f as u64, id as u64]);
        let headline = title(&mut rng);
        let route = if Rng::seeded(&[7, f as u64, id as u64]).below(100) < redirect_pct { "r" } else { "a" };
        x.push_str(&format!(
            "<item><title>{headline}</title><link>http://{host}/{route}/{f}/{id}</link>\
             <guid>bench-{f}-{id}</guid><pubDate>Sat, {:02} Nov 2026 {:02}:{:02}:00 GMT</pubDate>\
             <description>{headline}</description></item>",
            1 + id / 1440 % 28, id / 60 % 24, id % 60,
        ));
    }
    x.push_str("</channel></rss>");
    x
}

/// Encoded test images. JPEGs are photo-like (gradients, blocks, grain); PNG
/// and WebP are flat graphics, as screenshots and diagrams usually are.
struct Images {
    variants: Vec<(&'static str, Vec<u8>)>,
    /// Percent thresholds matching `variants`.
    cumulative: Vec<u64>,
    favicon: Vec<u8>,
}

fn picture(w: u32, h: u32, seed: u64, grain_amplitude: u64) -> image::RgbImage {
    let mut rng = Rng::seeded(&[seed, w as u64]);
    let blocks: Vec<(u32, u32, u32, u32, [u8; 3])> = (0..24)
        .map(|_| {
            let (x, y) = (rng.below(w as u64) as u32, rng.below(h as u64) as u32);
            let c = [rng.below(256) as u8, rng.below(256) as u8, rng.below(256) as u8];
            (x, y, 20 + rng.below(w as u64 / 4) as u32, 20 + rng.below(h as u64 / 4) as u32, c)
        })
        .collect();
    let mut grain = Rng::seeded(&[seed, 99]);
    image::RgbImage::from_fn(w, h, |x, y| {
        let mut px = [(x * 255 / w) as u8, (y * 255 / h) as u8, ((x + y) * 255 / (w + h)) as u8];
        for (bx, by, bw, bh, c) in &blocks {
            if x >= *bx && x < bx + bw && y >= *by && y < by + bh {
                px = *c;
            }
        }
        let n = grain.below(2 * grain_amplitude + 1) as i16 - grain_amplitude as i16;
        image::Rgb(px.map(|v| (v as i16 + n).clamp(0, 255) as u8))
    })
}

fn encode(img: &image::RgbImage, format: image::ImageFormat) -> Vec<u8> {
    let mut buf = Vec::new();
    if format == image::ImageFormat::Jpeg {
        let enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, 80);
        img.write_with_encoder(enc).unwrap();
    } else {
        img.write_to(&mut Cursor::new(&mut buf), format).unwrap();
    }
    buf
}

impl Images {
    fn generate() -> Self {
        use image::ImageFormat::{Jpeg, Png, WebP};
        // (share %, content type, width, height, format)
        let mix = [
            (45, "image/jpeg", 1200, 800, Jpeg),
            (15, "image/jpeg", 2000, 1333, Jpeg),
            (20, "image/jpeg", 440, 293, Jpeg),
            (10, "image/png", 900, 500, Png),
            (10, "image/webp", 800, 533, WebP),
        ];
        let mut variants = Vec::new();
        let mut cumulative = Vec::new();
        let mut total = 0;
        for (i, (share, mime, w, h, format)) in mix.into_iter().enumerate() {
            let grain = if format == Jpeg { 6 } else { 0 };
            let bytes = encode(&picture(w, h, i as u64, grain), format);
            println!("image variant {mime} {w}x{h}: {} KB, {share}%", bytes.len() / 1024);
            total += share;
            cumulative.push(total);
            variants.push((mime, bytes));
        }
        let favicon = encode(&picture(64, 64, 42, 0), Png);
        Images { variants, cumulative, favicon }
    }

    fn pick(&self, f: usize, id: usize, k: usize) -> (&'static str, &[u8]) {
        let roll = Rng::seeded(&[3, f as u64, id as u64, k as u64]).below(100);
        let i = self.cumulative.iter().position(|c| roll < *c).unwrap_or(0);
        (self.variants[i].0, &self.variants[i].1)
    }
}

struct Server {
    opts:     Opts,
    images:   Images,
    /// Id of the oldest article currently in every feed.
    first_id: AtomicUsize,
    /// When the shared link is next free (one budget for all connections).
    link:     Mutex<Instant>,
    pages:    AtomicUsize,
    imgs:     AtomicUsize,
    feeds:    AtomicUsize,
    not_modified: AtomicUsize,
    redirects: AtomicUsize,
}

impl Server {
    /// Blocks for as long as `bytes` occupy the shared link.
    fn pace(&self, bytes: usize) {
        if self.opts.bytes_per_s == 0 {
            return;
        }
        let cost = Duration::from_secs_f64(bytes as f64 / self.opts.bytes_per_s as f64);
        let done = {
            let mut next_free = self.link.lock().unwrap();
            let start = (*next_free).max(Instant::now());
            *next_free = start + cost;
            *next_free
        };
        std::thread::sleep(done.saturating_duration_since(Instant::now()));
    }

    fn send(&self, out: &mut TcpStream, status: &str, headers: &str, mime: &str, body: &[u8]) -> std::io::Result<()> {
        std::thread::sleep(self.opts.latency);
        let head = format!(
            "HTTP/1.1 {status}\r\nContent-Type: {mime}\r\nContent-Length: {}\r\n{headers}Connection: keep-alive\r\n\r\n",
            body.len(),
        );
        out.write_all(head.as_bytes())?;
        // Text would travel gzip-compressed on a real site.
        let wire_divisor = if mime.starts_with("image/") { 1 } else { 4 };
        for chunk in body.chunks(16 * 1024) {
            self.pace(chunk.len() / wire_divisor);
            out.write_all(chunk)?;
        }
        out.flush()
    }

    fn handle(&self, out: &mut TcpStream, path: &str, host: &str, if_none_match: Option<&str>) -> std::io::Result<()> {
        let seg: Vec<&str> = path.trim_start_matches('/').split(['/', '?']).collect();
        let num = |i: usize| seg.get(i).and_then(|s| s.trim_end_matches(".xml").parse::<usize>().ok());
        match (seg[0], num(1), num(2), num(3)) {
            ("feed", Some(f), _, _) if f < self.opts.feeds => {
                let first = self.first_id.load(Ordering::SeqCst);
                let etag = format!("\"w{first}\"");
                if if_none_match == Some(etag.as_str()) {
                    self.not_modified.fetch_add(1, Ordering::Relaxed);
                    return self.send(out, "304 Not Modified", &format!("ETag: {etag}\r\n"), "application/rss+xml", b"");
                }
                self.feeds.fetch_add(1, Ordering::Relaxed);
                let xml = feed_xml(f, first, self.opts.articles, host, self.opts.redirect_pct);
                self.send(out, "200 OK", &format!("ETag: {etag}\r\n"), "application/rss+xml", xml.as_bytes())
            }
            ("a", Some(f), Some(id), _) => {
                self.pages.fetch_add(1, Ordering::Relaxed);
                let page = article_page(f, id, self.opts.images);
                self.send(out, "200 OK", "", "text/html; charset=utf-8", page.as_bytes())
            }
            ("r", Some(f), Some(id), _) => {
                self.redirects.fetch_add(1, Ordering::Relaxed);
                self.send(out, "302 Found", &format!("Location: /a/{f}/{id}\r\n"), "text/html", b"<html><body>Moved</body></html>")
            }
            ("img", Some(f), Some(id), Some(k)) => {
                self.imgs.fetch_add(1, Ordering::Relaxed);
                let (mime, bytes) = self.images.pick(f, id, k);
                self.send(out, "200 OK", "", mime, bytes)
            }
            ("favicon.ico", ..) => self.send(out, "200 OK", "", "image/png", &self.images.favicon),
            ("", ..) => self.send(
                out, "200 OK", "", "text/html",
                b"<html><head><title>Bench Site</title><link rel=\"icon\" href=\"/favicon.ico\"></head><body></body></html>",
            ),
            ("_ctl", ..) if seg.get(1) == Some(&"advance") => {
                let n = path.rsplit('=').next().and_then(|v| v.parse().ok()).unwrap_or(1);
                self.first_id.fetch_add(n, Ordering::SeqCst);
                out.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nok\n")
            }
            ("_ctl", ..) => {
                let body = format!(
                    "feeds={} not_modified={} pages={} redirects={} images={}\n",
                    self.feeds.load(Ordering::Relaxed), self.not_modified.load(Ordering::Relaxed),
                    self.pages.load(Ordering::Relaxed), self.redirects.load(Ordering::Relaxed),
                    self.imgs.load(Ordering::Relaxed),
                );
                write!(out, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.len())
            }
            _ => self.send(out, "404 Not Found", "", "text/html", b"<html><body>Not found</body></html>"),
        }
    }

    fn serve(&self, stream: TcpStream) -> std::io::Result<()> {
        stream.set_nodelay(true)?;
        let mut out = stream.try_clone()?;
        let mut reader = BufReader::new(stream);
        loop {
            let mut request_line = String::new();
            if reader.read_line(&mut request_line)? == 0 {
                return Ok(());
            }
            let path = request_line.split_whitespace().nth(1).unwrap_or("/").to_string();
            let (mut host, mut if_none_match) = (String::from("localhost"), None);
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line)? == 0 || line.trim().is_empty() {
                    break;
                }
                if let Some((name, value)) = line.split_once(':') {
                    match name.to_ascii_lowercase().as_str() {
                        "host" => host = value.trim().to_string(),
                        "if-none-match" => if_none_match = Some(value.trim().to_string()),
                        _ => {}
                    }
                }
            }
            self.handle(&mut out, &path, &host, if_none_match.as_deref())?;
        }
    }
}

fn main() {
    let opts = Opts::parse();
    let listener = TcpListener::bind(("0.0.0.0", opts.port)).expect("bind");
    let server = Arc::new(Server {
        images: Images::generate(),
        first_id: AtomicUsize::new(0),
        link: Mutex::new(Instant::now()),
        pages: AtomicUsize::new(0),
        imgs: AtomicUsize::new(0),
        feeds: AtomicUsize::new(0),
        not_modified: AtomicUsize::new(0),
        redirects: AtomicUsize::new(0),
        opts,
    });
    println!(
        "bench_server ready on :{} ({} feeds x {} articles x {} images, {} ms latency, {} B/s)",
        server.opts.port, server.opts.feeds, server.opts.articles, server.opts.images,
        server.opts.latency.as_millis(), server.opts.bytes_per_s,
    );
    for stream in listener.incoming().flatten() {
        let server = server.clone();
        std::thread::spawn(move || {
            let _ = server.serve(stream);
        });
    }
}
