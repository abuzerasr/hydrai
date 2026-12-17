//! Files between agents: pictures, charts, short videos, sound, documents.
//!
//! An agent's answer is text, so a file travels as a link in that text:
//! `https://<hydrai>/f/<id>/<name>`. The id is random and can't be guessed;
//! whoever has the link can open the file, for a day, then it is deleted.
//! Apps that can show pictures also get the picture itself next to the text.
//!
//! What a file is gets decided by its first bytes, never by what the sender
//! says, and only passive kinds are kept: nothing here runs in a browser.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use axum::body::Bytes;
use axum::extract::{Path as UrlPath, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use serde_json::{json, Value};

use crate::app::AppState;

pub const MAX_FILE: usize = 20 * 1024 * 1024;
/// All kept files together.
const MAX_TOTAL: u64 = 1024 * 1024 * 1024;
const MAX_FILES: usize = 5;
const KEPT: Duration = Duration::from_secs(24 * 3600);
const ID: usize = 32;
/// The longest side of a small version, in pixels.
const PREVIEW: u32 = 1280;
const MAX_SHOWN_TEXT: usize = 50_000;

pub struct Files {
    dir: PathBuf,
    /// Pictures are unpacked one at a time: a big one needs a lot of memory.
    unpack: tokio::sync::Semaphore,
    /// Room for all files on work desks together.
    desk_room: std::sync::atomic::AtomicU64,
}

/// Room for desk files, all desks together.
pub const DESK_ROOM: u64 = 5 * 1024 * 1024 * 1024;
/// A file dropped on a desk in the dashboard.
pub const MAX_DESK_FILE: usize = 100 * 1024 * 1024;
/// Desk files live in their own folder, which the one-day clean-up skips.
const DESKS: &str = "desks";

impl Default for Files {
    fn default() -> Self {
        let dir = std::env::var_os("HYDRAI_FILES_DIR").filter(|d| !d.is_empty());
        Files {
            dir: dir.map_or_else(|| std::env::temp_dir().join("hydrai-files"), PathBuf::from),
            unpack: tokio::sync::Semaphore::new(1),
            desk_room: DESK_ROOM.into(),
        }
    }
}

/// A kept file: what its link says about it.
#[derive(Clone, Debug, PartialEq)]
pub struct Link {
    id: String,
    name: String,
    /// Kept on a work desk (`/df/…`), not for a day (`/f/…`).
    desk: bool,
}

impl Link {
    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn on_desk(&self) -> bool {
        self.desk
    }
    /// The link without an address in front: `/f/{id}/{name}` or `/df/{id}/{name}`.
    pub fn path(&self) -> String {
        format!("/{}/{}/{}", if self.desk { "df" } else { "f" }, self.id, self.name)
    }
}

// ───────────────────────── what is it? ─────────────────────────

const TEXTS: &[&str] = &[
    "txt", "md", "csv", "tsv", "json", "xml", "yaml", "yml", "toml", "html", "svg", "css", "js", "ts", "py", "rs", "go", "sh", "sql", "log",
];

fn extension(name: &str) -> String {
    name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default()
}

/// (media type, file extension), or `None` for something Hydrai doesn't carry.
fn kind(data: &[u8], name: &str) -> Option<(&'static str, String)> {
    let ext = extension(name);
    let is = |m, e: &str| Some((m, e.to_string()));
    match data {
        [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, ..] => is("image/png", "png"),
        [0xff, 0xd8, 0xff, ..] => is("image/jpeg", "jpg"),
        [b'G', b'I', b'F', b'8', ..] => is("image/gif", "gif"),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => is("image/webp", "webp"),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'A', b'V', b'E', ..] => is("audio/wav", "wav"),
        [_, _, _, _, b'f', b't', b'y', b'p', a, b, c, d, ..] => match &[*a, *b, *c, *d] {
            b"avif" => is("image/avif", "avif"),
            b"heic" | b"heix" | b"mif1" => is("image/heic", "heic"),
            b"M4A " | b"M4B " => is("audio/mp4", "m4a"),
            b"qt  " => is("video/quicktime", "mov"),
            _ => is("video/mp4", "mp4"),
        },
        [0x1a, 0x45, 0xdf, 0xa3, ..] => is("video/webm", "webm"),
        [b'O', b'g', b'g', b'S', ..] => is("audio/ogg", "ogg"),
        [b'I', b'D', b'3', ..] | [0xff, 0xfb | 0xf3 | 0xf2, ..] => is("audio/mpeg", "mp3"),
        [b'%', b'P', b'D', b'F', b'-', ..] => is("application/pdf", "pdf"),
        [b'P', b'K', 3, 4, ..] => match ext.as_str() {
            "docx" => is("application/vnd.openxmlformats-officedocument.wordprocessingml.document", "docx"),
            "xlsx" => is("application/vnd.openxmlformats-officedocument.spreadsheetml.sheet", "xlsx"),
            "pptx" => is("application/vnd.openxmlformats-officedocument.presentationml.presentation", "pptx"),
            _ => None,
        },
        // Served as plain text, so a web page or script stays something to read.
        d if !d.is_empty() && !d.contains(&0) && std::str::from_utf8(d).is_ok() => is(
            "text/plain; charset=utf-8",
            if TEXTS.contains(&ext.as_str()) { &ext } else { "txt" },
        ),
        _ => None,
    }
}

/// A short, plain name with the extension the content really has.
fn clean_name(name: &str, ext: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let stem = match base.rsplit_once('.') {
        Some((s, _)) if !s.is_empty() => s,
        _ => base,
    };
    let mut s: String = stem
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '-' })
        .take(60)
        .collect();
    while s.contains("--") {
        s = s.replace("--", "-");
    }
    let s = s.trim_matches('-');
    format!("{}.{ext}", if s.is_empty() { "file" } else { s })
}

fn size(n: u64) -> String {
    match n {
        0..=999_999 => format!("{} KB", n.div_ceil(1000)),
        _ => format!("{:.1} MB", n as f64 / 1e6),
    }
}

// ───────────────────────── keeping ─────────────────────────

impl Files {
    fn path(&self, l: &Link) -> PathBuf {
        let dir = if l.desk { self.dir.join(DESKS) } else { self.dir.clone() };
        dir.join(&l.id).join(&l.name)
    }

    /// For tests: less room for desk files.
    pub fn set_desk_room(&self, bytes: u64) {
        self.desk_room.store(bytes, std::sync::atomic::Ordering::Relaxed);
    }

    /// Bytes all desk files use together.
    pub async fn desk_space(&self) -> u64 {
        let mut used = 0;
        let Ok(mut ids) = tokio::fs::read_dir(self.dir.join(DESKS)).await else {
            return 0;
        };
        while let Ok(Some(id)) = ids.next_entry().await {
            if let Ok(mut files) = tokio::fs::read_dir(id.path()).await {
                while let Ok(Some(f)) = files.next_entry().await {
                    used += f.metadata().await.map_or(0, |m| m.len());
                }
            }
        }
        used
    }

    /// Throw away a desk file (its desk is deleted, or done for long enough).
    pub async fn remove(&self, l: &Link) {
        if l.desk {
            if let Some(dir) = self.path(l).parent() {
                tokio::fs::remove_dir_all(dir).await.ok();
            }
        }
    }

    async fn kept(&self) -> Vec<(PathBuf, u64, SystemTime)> {
        let mut out = Vec::new();
        let Ok(mut ids) = tokio::fs::read_dir(&self.dir).await else {
            return out;
        };
        while let Ok(Some(id)) = ids.next_entry().await {
            // Only one-day files: the desks folder is not one of them.
            if id.file_name().len() != ID {
                continue;
            }
            let (mut bytes, mut at) = (0, SystemTime::UNIX_EPOCH);
            if let Ok(mut files) = tokio::fs::read_dir(id.path()).await {
                while let Ok(Some(f)) = files.next_entry().await {
                    if let Ok(m) = f.metadata().await {
                        bytes += m.len();
                        at = at.max(m.modified().unwrap_or(at));
                    }
                }
            }
            out.push((id.path(), bytes, at));
        }
        out
    }

    /// Delete what is older than a day. Returns how many files went.
    pub async fn prune(&self) -> usize {
        let mut n = 0;
        for (path, bytes, at) in self.kept().await {
            let fresh = at.elapsed().map_or(true, |age| age < KEPT);
            // An empty folder is a file that is being written right now.
            let empty = bytes == 0
                && path
                    .metadata()
                    .and_then(|m| m.modified())
                    .is_ok_and(|t| t.elapsed().is_ok_and(|a| a < KEPT));
            if !fresh && !empty && tokio::fs::remove_dir_all(&path).await.is_ok() {
                n += 1;
            }
        }
        n
    }

    async fn read(&self, l: &Link) -> Option<Vec<u8>> {
        let path = self.path(l);
        let m = tokio::fs::metadata(&path).await.ok()?;
        if !m.is_file() || (!l.desk && m.modified().ok()?.elapsed().is_ok_and(|a| a > KEPT)) {
            return None;
        }
        tokio::fs::read(&path).await.ok()
    }
}

/// Keep a file for a day.
pub async fn save(state: &AppState, name: &str, data: &[u8]) -> Result<Link, String> {
    if data.len() > MAX_FILE {
        return Err(format!("the file is too big (at most {})", size(MAX_FILE as u64)));
    }
    let (_, ext) = kind(data, name).ok_or("Hydrai carries pictures, video, sound, PDF, office files and text, not this kind of file")?;
    let used: u64 = state.files.kept().await.iter().map(|f| f.1).sum();
    if used + data.len() as u64 > MAX_TOTAL {
        return Err("too many files today; try again tomorrow".into());
    }
    let l = Link {
        id: crate::door::random_id(),
        name: clean_name(name, &ext),
        desk: false,
    };
    write(state, &l, data).await?;
    tracing::info!(name = %l.name, bytes = data.len(), "keeping a file for a day");
    Ok(l)
}

async fn write(state: &AppState, l: &Link, data: &[u8]) -> Result<(), String> {
    let path = state.files.path(l);
    let write = async {
        tokio::fs::create_dir_all(path.parent().unwrap_or(Path::new("."))).await?;
        tokio::fs::write(&path, data).await
    };
    write.await.map_err(|e| {
        tracing::warn!(error = %e, "could not keep a file");
        "Hydrai could not keep the file".to_string()
    })
}

/// Keep a file on a work desk, for as long as the desk keeps it.
pub async fn save_on_desk(state: &AppState, name: &str, data: &[u8], max: usize) -> Result<Link, String> {
    if data.len() > max {
        return Err(format!("{name} is too big (at most {})", size(max as u64)));
    }
    let (_, ext) = kind(data, name)
        .ok_or_else(|| format!("{name}: Hydrai carries pictures, video, sound, PDF, office files and text, not this kind of file"))?;
    let room = state.files.desk_room.load(std::sync::atomic::Ordering::Relaxed);
    if state.files.desk_space().await + data.len() as u64 > room {
        return Err(format!(
            "the desks are full ({} for all desks); delete a desk or mark old ones done",
            size(room)
        ));
    }
    let l = Link {
        id: crate::door::random_id(),
        name: clean_name(name, &ext),
        desk: true,
    };
    write(state, &l, data).await?;
    tracing::info!(name = %l.name, bytes = data.len(), "keeping a file on a desk");
    Ok(l)
}

/// Copy a file onto a desk. A desk file stays as it is; a one-day file is
/// copied, so its old link keeps working too.
pub async fn to_desk(state: &AppState, l: &Link) -> Result<Link, String> {
    // Always a copy: each desk owns its files, so deleting one desk never
    // takes a file away from another.
    let data = state
        .files
        .read(l)
        .await
        .ok_or_else(|| format!("{} is gone (files sent between agents are kept for a day)", l.name))?;
    save_on_desk(state, &l.name, &data, MAX_FILE).await
}

// ───────────────────────── links ─────────────────────────

/// The files this text links to. Having the link is the right to open it.
pub fn mentioned(text: &str) -> Vec<Link> {
    let ok = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    let mut out: Vec<Link> = Vec::new();
    // `/df/` never holds `/f/`, so each link is found once.
    let parts = text.split("/f/").skip(1).map(|p| (p, false));
    for (part, desk) in parts.chain(text.split("/df/").skip(1).map(|p| (p, true))) {
        let Some((id, rest)) = part.split_once('/') else { continue };
        let name: String = rest.chars().take_while(|c| ok(*c) || *c == '.').take(80).collect();
        let name = name.trim_end_matches('.').to_string();
        if id.len() == ID && id.chars().all(ok) && !name.is_empty() && !name.starts_with('.') {
            let l = Link { id: id.into(), name, desk };
            if !out.contains(&l) && out.len() < 4 * MAX_FILES {
                out.push(l);
            }
        }
    }
    out
}

/// Only the one-day files this text links to. Desk files never travel this
/// way: only the desk tools (with the owner's switch) and the dashboard give them.
pub fn mentioned_day(text: &str) -> Vec<Link> {
    mentioned(text).into_iter().filter(|l| !l.desk).collect()
}

/// The text with a list of these files under it.
pub async fn with_links(state: &AppState, text: &str, links: &[Link]) -> String {
    if !links.iter().any(|l| !l.desk) {
        return text.to_string();
    }
    let base = match crate::door::address(state).await {
        u if !u.is_empty() => u,
        _ => std::env::var("HYDRAI_PUBLIC_URL").unwrap_or_default(),
    };
    let mut out = format!("{}\n\nFiles (the links work for a day):", text.trim_end());
    for l in links.iter().filter(|l| !l.desk) {
        let bytes = tokio::fs::metadata(state.files.path(l)).await.map_or(0, |m| m.len());
        out += &format!(
            "\n- {} ({}): {}/f/{}/{}",
            l.name,
            size(bytes),
            base.trim_end_matches('/'),
            l.id,
            l.name
        );
    }
    out.trim_start().to_string()
}

/// How an app gets a picture: as small as the web needs, or as it is.
#[derive(Clone, Copy, PartialEq)]
pub enum Show {
    Small,
    Original,
}

/// An MCP result: the text, and the pictures it links to as pictures.
pub async fn result(state: &AppState, text: String, show: Show) -> Value {
    let mut content = vec![json!({"type": "text", "text": text})];
    for l in mentioned_day(&text).iter().take(4) {
        if let Some(p) = picture(state, l, show).await {
            content.push(p);
        }
    }
    json!({"content": content, "isError": false})
}

async fn picture(state: &AppState, l: &Link, show: Show) -> Option<Value> {
    if !matches!(extension(&l.name).as_str(), "png" | "jpg" | "gif" | "webp") {
        return None;
    }
    let data = state.files.read(l).await?;
    let _one = state.files.unpack.acquire().await.ok()?;
    let limit = if show == Show::Original { 4_000_000 } else { 300_000 };
    let (mime, data) = tokio::task::spawn_blocking(move || small(data, limit)).await.ok()??;
    Some(json!({"type": "image", "data": B64.encode(data), "mimeType": mime}))
}

/// The picture itself when it is small enough, else a JPEG that is.
fn small(data: Vec<u8>, limit: usize) -> Option<(&'static str, Vec<u8>)> {
    let open = |d| image::ImageReader::new(std::io::Cursor::new(d)).with_guessed_format().ok();
    let (w, h) = open(data.as_slice())?.into_dimensions().ok()?;
    if data.len() <= limit && w.max(h) <= 4096 {
        return Some((kind(&data, "")?.0, data));
    }
    let mut r = open(data.as_slice())?;
    let mut max = image::Limits::default();
    max.max_alloc = Some(96 * 1024 * 1024);
    r.limits(max);
    let pic = r.decode().ok()?.thumbnail(PREVIEW, PREVIEW).to_rgba8();
    // JPEG has no see-through parts: put them on white.
    let flat = image::RgbImage::from_fn(pic.width(), pic.height(), |x, y| {
        let p = pic.get_pixel(x, y).0;
        let a = p[3] as u32;
        image::Rgb([0, 1, 2].map(|i| ((p[i] as u32 * a + 255 * (255 - a)) / 255) as u8))
    });
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 85)
        .encode_image(&flat)
        .ok()?;
    Some(("image/jpeg", out))
}

// ───────────────────────── files from and for apps and agents ─────────────────────────

/// The schema ChatGPT asks for before it hands files to a tool.
pub fn param_schema(what: &str) -> Value {
    json!({"type": "array", "maxItems": MAX_FILES, "description": what, "items": {"type": "object",
        "properties": {
            "download_url": {"type": "string"}, "file_id": {"type": "string"},
            "mime_type": {"type": "string"}, "file_name": {"type": "string"}},
        "required": ["download_url", "file_id"], "additionalProperties": false}})
}

/// Fetch the files an app passed to a tool (see [`param_schema`]).
pub async fn from_app(state: &AppState, files: &Value) -> Result<Vec<Link>, String> {
    let list = match files {
        Value::Null => return Ok(vec![]),
        Value::Array(a) => a.clone(),
        one => vec![one.clone()],
    };
    if list.len() > MAX_FILES {
        return Err(format!("send at most {MAX_FILES} files"));
    }
    let mut out = Vec::new();
    for f in &list {
        let url = f["download_url"]
            .as_str()
            .ok_or("that file arrived without its content; attach the file itself")?;
        let data = download(state, url).await.map_err(|e| format!("could not get the file: {e}"))?;
        let path = reqwest::Url::parse(url).map(|u| u.path().to_string()).unwrap_or_default();
        out.push(save(state, f["file_name"].as_str().unwrap_or(&path), &data).await?);
    }
    Ok(out)
}

/// Only from public https addresses, also after a redirect.
async fn download(state: &AppState, url: &str) -> Result<Vec<u8>, String> {
    let mut url = url.to_string();
    for _ in 0..4 {
        let (u, http) = crate::wake::public_client(state, &url, Duration::from_secs(60)).await?;
        let mut r = http.get(u.clone()).send().await.map_err(|_| "no answer")?;
        if r.status().is_redirection() {
            let to = r
                .headers()
                .get(header::LOCATION)
                .and_then(|l| l.to_str().ok())
                .ok_or("bad redirect")?;
            url = u.join(to).map_err(|_| "bad redirect")?.to_string();
            continue;
        }
        if !r.status().is_success() {
            return Err(format!("status {}", r.status().as_u16()));
        }
        let mut data = Vec::new();
        while let Some(c) = r.chunk().await.map_err(|_| "it stopped halfway")? {
            if data.len() + c.len() > MAX_FILE {
                return Err(format!("it is too big (at most {})", size(MAX_FILE as u64)));
            }
            data.extend_from_slice(&c);
        }
        return Ok(data);
    }
    Err("too many redirects".into())
}

/// The files a job links to, as parts of an OpenAI chat message.
pub async fn as_parts(state: &AppState, text: &str) -> Vec<Value> {
    let (mut out, mut total) = (Vec::new(), 0);
    for l in mentioned_day(text).iter().take(MAX_FILES) {
        let Some(data) = state.files.read(l).await else { continue };
        total += data.len();
        if total > MAX_FILE {
            break;
        }
        let mime = kind(&data, &l.name).map_or("application/octet-stream", |k| k.0);
        let mime = mime.split(';').next().unwrap_or(mime);
        out.push(json!({"type": "file", "file": {"filename": l.name, "file_data": format!("data:{mime};base64,{}", B64.encode(data))}}));
    }
    out
}

/// Files in an agent's OpenAI-style answer: `message.files` (like a file part
/// in a question) or `message.images` (data addresses, as image models do).
pub async fn from_message(state: &AppState, msg: &Value) -> Vec<Link> {
    let list = |k: &str| msg[k].as_array().cloned().unwrap_or_default();
    let files = list("files").into_iter().map(|f| {
        let f = if f["file"].is_object() { f["file"].clone() } else { f };
        (f["filename"].as_str().unwrap_or("file").to_string(), f["file_data"].clone())
    });
    let images = list("images")
        .into_iter()
        .map(|i| ("picture".to_string(), i["image_url"]["url"].clone()));
    let mut out = Vec::new();
    for (name, data) in files.chain(images).take(MAX_FILES) {
        let b64 = data
            .as_str()
            .and_then(|d| d.strip_prefix("data:"))
            .and_then(|d| d.split_once(";base64,"));
        let Some(bytes) = b64.and_then(|(_, b)| B64.decode(b).ok()) else {
            continue;
        };
        match save(state, &name, &bytes).await {
            Ok(l) => out.push(l),
            Err(e) => tracing::warn!(error = %e, "left out a file of an agent"),
        }
    }
    out
}

pub fn open_tool() -> Value {
    json!({
        "name": "open_file", "title": "Open a file",
        "description": "Look at a file that an agent sent or that is on a work desk: give its Hydrai link and get the picture or the text.",
        "inputSchema": {"type": "object", "required": ["link"], "properties": {
            "link": {"type": "string", "description": "The file's link"}}},
        "annotations": {"readOnlyHint": true, "destructiveHint": false, "openWorldHint": false},
    })
}

/// `desks`: may this caller open files on work desks?
pub async fn open(state: &AppState, link: &str, desks: bool) -> Value {
    let gone = || crate::mcp::text_result("no such file; files are kept for a day", true);
    let Some(l) = mentioned(link).into_iter().next() else {
        return gone();
    };
    if l.desk && !desks {
        return crate::mcp::text_result(crate::desks::OFF, true);
    }
    if let Some(p) = picture(state, &l, Show::Small).await {
        return json!({"content": [{"type": "text", "text": l.name}, p], "isError": false});
    }
    let Some(data) = state.files.read(&l).await else {
        return gone();
    };
    match String::from_utf8(data) {
        Ok(t) if TEXTS.contains(&extension(&l.name).as_str()) => {
            let cut = t.chars().count() > MAX_SHOWN_TEXT;
            let t: String = t.chars().take(MAX_SHOWN_TEXT).collect();
            crate::mcp::text_result(if cut { format!("{t}\n(cut here: the file is longer)") } else { t }, false)
        }
        _ => crate::mcp::text_result(format!("{} can't be shown here. The link itself opens it.", l.name), false),
    }
}

// ───────────────────────── over HTTP ─────────────────────────

/// `GET /f/{id}/{name}`
pub async fn get(State(state): State<AppState>, UrlPath((id, name)): UrlPath<(String, String)>, headers: HeaderMap) -> Response {
    serve(&state, &format!("/f/{id}/{name}"), &headers).await
}

/// `GET /df/{id}/{name}`: a file on a work desk. Never at the front door, and
/// only for the owner's dashboard or a key with desks switched on.
pub async fn get_desk(State(state): State<AppState>, UrlPath((id, name)): UrlPath<(String, String)>, headers: HeaderMap) -> Response {
    if !crate::desks::may_fetch(&state, &headers).await {
        return StatusCode::NOT_FOUND.into_response();
    }
    serve(&state, &format!("/df/{id}/{name}"), &headers).await
}

async fn serve(state: &AppState, asked: &str, headers: &HeaderMap) -> Response {
    let found = mentioned(asked).into_iter().next().filter(|l| l.path() == asked);
    let Some(l) = found else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(data) = state.files.read(&l).await else {
        return (StatusCode::NOT_FOUND, "This file is gone. Hydrai keeps files for a day.").into_response();
    };
    let (mime, _) = kind(&data, &l.name).unwrap_or(("application/octet-stream", String::new()));
    let inline = ["image/", "video/", "audio/", "text/", "application/pdf"]
        .iter()
        .any(|p| mime.starts_with(p));
    let way = if inline { "inline" } else { "attachment" };
    let mut r = send(Bytes::from(data), headers.get(header::RANGE).and_then(|v| v.to_str().ok()));
    let h = r.headers_mut();
    let way = format!("{way}; filename=\"{}\"", l.name);
    for (k, v) in [
        (header::CONTENT_TYPE, mime),
        (header::CONTENT_DISPOSITION, way.as_str()),
        (header::ACCEPT_RANGES, "bytes"),
        (header::CACHE_CONTROL, "private, no-store"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::REFERRER_POLICY, "no-referrer"),
        (header::X_FRAME_OPTIONS, "DENY"),
        (
            header::CONTENT_SECURITY_POLICY,
            "default-src 'none'; img-src 'self'; media-src 'self'; style-src 'unsafe-inline'; frame-ancestors 'none'",
        ),
    ] {
        if let Ok(v) = v.parse() {
            h.insert(k, v);
        }
    }
    h.insert("x-robots-tag", header::HeaderValue::from_static("noindex"));
    r
}

/// All of it, or the one part a video player asked for.
fn send(data: Bytes, range: Option<&str>) -> Response {
    let all = data.len();
    let part = range.and_then(|r| r.strip_prefix("bytes=")).and_then(|r| r.split_once('-'));
    let part = part.and_then(|(a, b)| match (a.parse::<usize>(), b.parse::<usize>()) {
        (Ok(a), Ok(b)) if a <= b => Some((a, b.min(all.saturating_sub(1)))),
        (Ok(a), Err(_)) if b.is_empty() => Some((a, all.saturating_sub(1))),
        (Err(_), Ok(n)) if a.is_empty() && n > 0 => Some((all.saturating_sub(n), all.saturating_sub(1))),
        _ => None,
    });
    match part {
        Some((a, _)) if a >= all => (
            StatusCode::RANGE_NOT_SATISFIABLE,
            [(header::CONTENT_RANGE, format!("bytes */{all}"))],
        )
            .into_response(),
        Some((a, b)) => (
            StatusCode::PARTIAL_CONTENT,
            [(header::CONTENT_RANGE, format!("bytes {a}-{b}/{all}"))],
            data.slice(a..=b),
        )
            .into_response(),
        None => data.into_response(),
    }
}

/// `PUT /files/{name}` with a Hydrai key: an agent hands over a file and gets
/// its link, to write in a job or an answer.
pub async fn put(State(state): State<AppState>, UrlPath(name): UrlPath<String>, headers: HeaderMap, body: Bytes) -> Response {
    if let Err(e) = crate::outlets::admit(&state, &headers, crate::model::ApiKind::Openai).await {
        return e.into_response();
    }
    kept(&state, &name, &body).await
}

/// Keep an uploaded file and answer with its link.
pub async fn kept(state: &AppState, name: &str, body: &[u8]) -> Response {
    match save(state, name, body).await {
        Ok(l) => {
            let text = with_links(state, "", std::slice::from_ref(&l)).await;
            let url = text.rsplit(' ').next().unwrap_or("").to_string();
            Json(json!({"url": url, "name": l.name})).into_response()
        }
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({"error": e}))).into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_content_decides_what_a_file_is() {
        let k = |d: &[u8], n: &str| kind(d, n).map(|k| (k.0, k.1));
        let png = b"\x89PNG\r\n\x1a\n....";
        assert_eq!(k(png, "x.html").unwrap().1, "png");
        assert_eq!(k(b"\0\0\0\x20ftypisom....", "a").unwrap().0, "video/mp4");
        assert_eq!(k(b"<script>", "a.html").unwrap().0, "text/plain; charset=utf-8");
        assert_eq!(k(b"hello", "run.exe").unwrap().1, "txt");
        for (bad, name) in [
            (&b"MZ\0\0"[..], "a.png"),
            (b"PK\x03\x04..", "a.zip"),
            (b"\x7fELF\0", "a.txt"),
            (b"", "a.txt"),
        ] {
            assert!(k(bad, name).is_none(), "{name}");
        }
        assert_eq!(clean_name("../../my robot (1).jpeg", "png"), "my-robot-1.png");
        assert_eq!(clean_name("хаха.png", "png"), "file.png");
        assert_eq!(clean_name(".env", "txt"), "env.txt");
    }

    #[test]
    fn finds_links_in_text() {
        let id = "A".repeat(32);
        let t = format!("see https://h.example/f/{id}/a-b.png. and /f/{id}/a-b.png, /f/short/x.png /f/{id}/../x");
        assert_eq!(
            mentioned(&t),
            [Link {
                id: id.clone(),
                name: "a-b.png".into(),
                desk: false
            }]
        );
    }

    #[test]
    fn finds_desk_links_apart_from_day_links() {
        let id = "B".repeat(32);
        let t = format!("on the desk: http://h/df/{id}/cat.png and today /f/{id}/cat.png");
        let found = mentioned(&t);
        assert_eq!(found.len(), 2);
        assert!(found.iter().any(|l| l.desk && l.path() == format!("/df/{id}/cat.png")));
        assert!(found.iter().any(|l| !l.desk && l.path() == format!("/f/{id}/cat.png")));
    }

    #[test]
    fn big_pictures_get_smaller() {
        let pic = image::RgbaImage::from_fn(2000, 1000, |x, y| {
            let v = (x * 31 + y * 17).wrapping_mul(2654435761) >> 24;
            image::Rgba([v as u8, (v / 2) as u8, 9, 0])
        });
        let mut png = std::io::Cursor::new(Vec::new());
        pic.write_to(&mut png, image::ImageFormat::Png).unwrap();
        let png = png.into_inner();
        assert_eq!(small(png.clone(), usize::MAX).unwrap().0, "image/png");
        let (mime, jpg) = small(png, 1000).unwrap();
        let out = image::load_from_memory(&jpg).unwrap().to_rgb8();
        assert_eq!((mime, out.width(), out.height()), ("image/jpeg", 1280, 640));
        assert!(out.get_pixel(5, 5).0.iter().all(|c| *c > 245), "see-through becomes white");
    }
}
