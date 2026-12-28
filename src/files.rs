//! Temporary file sharing with the connected tablet.
//!
//! Nothing is reachable until a paired viewer asks for it over its encrypted
//! data channel. It then gets a secret that never travels again: every HTTP
//! request is signed with it for one action, one path and a short time, so
//! somebody listening on a plain HTTP network cannot browse or upload with what
//! they captured. Only the shared folders are visible, and every path is
//! resolved and checked to stay inside them.
use std::{
    collections::HashSet,
    fs,
    os::windows::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use axum::{
    body::Body,
    extract::{Query, Request, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use futures_util::StreamExt;
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::AsyncWriteExt;
use tokio_util::io::ReaderStream;
use windows::{
    core::PCWSTR,
    Win32::Storage::FileSystem::{MoveFileExW, MOVE_FILE_FLAGS},
};

use crate::server::App;

/// A secret is forgotten after this long without use...
const IDLE: Duration = Duration::from_secs(600);
/// ...and cannot start new requests after this long.
const LIFETIME: Duration = Duration::from_secs(3600);
const MAX_KEYS: usize = 32;
const MAX_UPLOAD: u64 = 8 << 30;
const MAX_ENTRIES: usize = 3000;
const HIDDEN_OR_SYSTEM: u32 = 0x2 | 0x4;
const REPARSE_POINT: u32 = 0x400;

#[derive(Serialize, Deserialize, Clone, Default)]
pub struct Config {
    /// Folders the user chose to share.
    pub folders: Vec<PathBuf>,
    /// Also share the whole user folder (without AppData and dot folders).
    pub home: bool,
}

struct Root {
    name: String,
    path: PathBuf,
}

struct Key {
    secret: String,
    created: Instant,
    used: Instant,
    /// Upload signatures already spent.
    spent: HashSet<Vec<u8>>,
}

pub struct Files {
    config: Mutex<Config>,
    file: PathBuf,
    home: Option<PathBuf>,
    /// Never served, whatever is shared: program data and our own keys.
    private: Vec<PathBuf>,
    keys: Mutex<Vec<Key>>,
}

impl Files {
    pub fn load(data: &Path, home: Option<PathBuf>, downloads: Option<PathBuf>) -> Files {
        let file = data.join("share.json");
        let config = fs::read(&file)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_else(|| Config {
                folders: downloads.into_iter().collect(),
                home: false,
            });
        let private = [Some(data.to_path_buf()), home.as_ref().map(|h| h.join("AppData"))]
            .into_iter()
            .flatten()
            .filter_map(|p| p.canonicalize().ok())
            .collect();
        Files {
            config: Mutex::new(config),
            file,
            home,
            private,
            keys: Mutex::new(Vec::new()),
        }
    }

    pub fn config(&self) -> Config {
        self.config.lock().unwrap().clone()
    }

    fn change(&self, edit: impl FnOnce(&mut Config)) {
        let mut config = self.config.lock().unwrap();
        edit(&mut config);
        let saved = serde_json::to_vec_pretty(&*config)
            .map_err(std::io::Error::other)
            .and_then(|bytes| fs::write(&self.file, bytes));
        if let Err(e) = saved {
            crate::logfile::line(&format!("could not save shared folders: {e}"));
        }
    }

    pub fn add_folder(&self, folder: PathBuf) {
        self.change(|c| {
            if !c.folders.contains(&folder) {
                c.folders.push(folder);
            }
        });
    }

    pub fn remove_folder(&self, index: usize) {
        self.change(|c| {
            if index < c.folders.len() {
                c.folders.remove(index);
            }
        });
        self.revoke();
    }

    pub fn toggle_home(&self) {
        self.change(|c| c.home = !c.home);
        self.revoke();
    }

    fn roots(&self) -> Vec<Root> {
        let config = self.config();
        let mut roots: Vec<Root> = config
            .folders
            .iter()
            .map(|path| Root {
                name: path
                    .file_name()
                    .map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into()),
                path: path.clone(),
            })
            .collect();
        if config.home {
            if let Some(path) = &self.home {
                roots.push(Root {
                    name: "내 사용자 폴더".into(),
                    path: path.clone(),
                });
            }
        }
        roots
    }

    pub fn root_names(&self) -> Vec<String> {
        self.roots().into_iter().map(|r| r.name).collect()
    }

    /// The real location of `relative` inside shared folder `root`, or `None`
    /// when it does not exist or may not be reached.
    fn resolve(&self, root: usize, relative: &str) -> Option<PathBuf> {
        let root = self.roots().into_iter().nth(root)?;
        let base = root.path.canonicalize().ok()?;
        let mut path = base.clone();
        for part in relative.split('/').filter(|p| !p.is_empty()) {
            // No "..", drive letters, streams or names Windows would silently alter.
            if part == "."
                || part == ".."
                || part.ends_with(['.', ' '])
                || part.chars().any(|c| c.is_control() || "\\:*?\"<>|".contains(c))
            {
                return None;
            }
            path.push(part);
        }
        // Follows links and short names, so the checks see the real target.
        let real = path.canonicalize().ok()?;
        let inside = real.strip_prefix(&base).ok()?;
        if self.private.iter().any(|p| real.starts_with(p)) {
            return None;
        }
        // Dot folders of the user folder (.ssh, .aws) stay private even when a
        // folder above them was picked as a share.
        if let Some(home) = self.home.as_ref().and_then(|h| h.canonicalize().ok()) {
            let dotted = real.strip_prefix(&home).is_ok_and(|under| {
                under
                    .components()
                    .any(|c| c.as_os_str().to_string_lossy().starts_with('.'))
            });
            if dotted {
                return None;
            }
        }
        let mut step = base.clone();
        for part in inside.components() {
            step.push(part);
            if fs::metadata(&step).ok()?.file_attributes() & HIDDEN_OR_SYSTEM != 0 {
                return None;
            }
        }
        Some(real)
    }

    fn list(&self, root: usize, relative: &str) -> Option<Vec<Value>> {
        let directory = self.resolve(root, relative)?;
        let mut entries: Vec<(bool, String, u64, u64)> = Vec::new();
        for entry in fs::read_dir(directory).ok()?.flatten() {
            if entries.len() >= MAX_ENTRIES {
                break;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let Ok(own) = entry.metadata() else { continue };
            if own.file_attributes() & HIDDEN_OR_SYSTEM != 0 || name.ends_with(".t2part") {
                continue;
            }
            // Anything that could be refused is simply not listed.
            let special = own.file_attributes() & REPARSE_POINT != 0
                || name.starts_with('.')
                || name.eq_ignore_ascii_case("AppData")
                || own.is_dir();
            let meta = if special {
                let child = format!("{relative}/{name}");
                let Some(real) = self.resolve(root, &child) else { continue };
                let Ok(meta) = fs::metadata(real) else { continue };
                meta
            } else {
                own
            };
            let modified = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs());
            entries.push((meta.is_dir(), name, meta.len(), modified));
        }
        entries.sort_by_cached_key(|(dir, name, ..)| (!dir, name.to_lowercase()));
        Some(
            entries
                .into_iter()
                .map(|(dir, name, size, modified)| {
                    json!({"name": name, "dir": dir, "size": size, "modified": modified})
                })
                .collect(),
        )
    }

    /// A new signing secret for a paired viewer.
    pub fn issue(&self) -> String {
        let mut bytes = [0u8; 32];
        SystemRandom::new()
            .fill(&mut bytes)
            .expect("system random source");
        let secret: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        let mut keys = self.keys.lock().unwrap();
        keys.retain(|k| k.used.elapsed() < IDLE);
        if keys.len() >= MAX_KEYS {
            keys.remove(0);
        }
        keys.push(Key {
            secret: secret.clone(),
            created: Instant::now(),
            used: Instant::now(),
            spent: HashSet::new(),
        });
        secret
    }

    /// Checks one signed request and returns the secret that signed it.
    fn verify(&self, request: &Signed) -> Option<String> {
        let now = unix_now();
        // Downloads may be retried by the browser; the rest happens at once.
        let longest = if request.action == "get" { 660 } else { 180 };
        if request.expires < now || request.expires > now + longest {
            return None;
        }
        let signature = unhex(request.signature)?;
        let message = request.message();
        let mut keys = self.keys.lock().unwrap();
        for key in keys.iter_mut() {
            if key.used.elapsed() >= IDLE || key.created.elapsed() >= LIFETIME {
                continue;
            }
            let secret = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, key.secret.as_bytes());
            if ring::hmac::verify(&secret, message.as_bytes(), &signature).is_err() {
                continue;
            }
            // An upload signature works once: replaying it cannot write again.
            if request.action == "put" && !key.spent.insert(signature.clone()) {
                return None;
            }
            key.used = Instant::now();
            return Some(key.secret.clone());
        }
        None
    }

    /// Whether a running transfer may go on. Also keeps the secret alive.
    fn alive(&self, secret: &str) -> bool {
        match self.keys.lock().unwrap().iter_mut().find(|k| k.secret == secret) {
            Some(key) => {
                key.used = Instant::now();
                true
            }
            None => false,
        }
    }

    pub fn revoke(&self) {
        self.keys.lock().unwrap().clear();
    }
}

struct Signed<'a> {
    action: &'a str,
    root: usize,
    path: &'a str,
    name: &'a str,
    expires: u64,
    nonce: &'a str,
    signature: &'a str,
}

impl Signed<'_> {
    fn message(&self) -> String {
        format!(
            "{}\n{}\n{}\n{}\n{}\n{}",
            self.action, self.root, self.path, self.name, self.expires, self.nonce
        )
    }
}

pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if text.len() != 64 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    (0..64)
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).ok())
        .collect()
}

/// Moves a finished upload into place, failing instead of replacing a file.
fn move_new(from: &Path, to: &Path) -> bool {
    let wide = |p: &Path| -> Vec<u16> { p.as_os_str().encode_wide().chain([0]).collect() };
    let (from, to) = (wide(from), wide(to));
    unsafe {
        MoveFileExW(PCWSTR(from.as_ptr()), PCWSTR(to.as_ptr()), MOVE_FILE_FLAGS(0)).is_ok()
    }
}

/// Removes the unfinished file however the upload ends, also when the request
/// is dropped half way.
struct Partial(PathBuf);

impl Drop for Partial {
    fn drop(&mut self) {
        // Already gone when the upload was moved into place.
        let _ = fs::remove_file(&self.0);
    }
}
/// A file name that is safe to create: no folders, no reserved names.
fn safe_name(name: &str) -> Option<String> {
    let last = name.rsplit(['/', '\\']).next()?;
    let cleaned: String = last
        .chars()
        .map(|c| if c.is_control() || "<>:\"|?*".contains(c) { '_' } else { c })
        .take(180)
        .collect();
    let cleaned = cleaned.trim().trim_end_matches(['.', ' ']);
    if cleaned.is_empty() {
        return None;
    }
    let stem = cleaned.split('.').next().unwrap_or("").to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ((stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.len() == 4
            && stem.ends_with(|c: char| c.is_ascii_digit()));
    // Dot files and our partial files would disappear from the list.
    let hidden = cleaned.starts_with('.') || cleaned.ends_with(".t2part");
    Some(if reserved || hidden {
        format!("_{cleaned}")
    } else {
        cleaned.to_string()
    })
}

/// `name`, or `name (1)`, `name (2)`... so nothing is ever overwritten.
fn free_path(directory: &Path, name: &str) -> PathBuf {
    let (stem, extension) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, format!(".{e}")),
        _ => (name, String::new()),
    };
    let mut path = directory.join(name);
    let mut n = 1;
    while path.exists() {
        path = directory.join(format!("{stem} ({n}){extension}"));
        n += 1;
    }
    path
}

// ---- HTTP ---------------------------------------------------------------

#[derive(Deserialize)]
pub struct Params {
    #[serde(default)]
    r: usize,
    #[serde(default)]
    p: String,
    #[serde(default)]
    name: String,
    /// Expiry (Unix seconds), random nonce and signature.
    #[serde(default)]
    e: u64,
    #[serde(default)]
    n: String,
    #[serde(default)]
    s: String,
}

fn signed<'a>(action: &'a str, params: &'a Params) -> Signed<'a> {
    Signed {
        action,
        root: params.r,
        path: &params.p,
        name: &params.name,
        expires: params.e,
        nonce: &params.n,
        signature: &params.s,
    }
}

pub async fn list(State(app): State<Arc<App>>, Query(params): Query<Params>) -> Response {
    if app.files.verify(&signed("list", &params)).is_none() {
        return StatusCode::FORBIDDEN.into_response();
    }
    match app.files.list(params.r, &params.p) {
        Some(entries) => Json(json!({"entries": entries})).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}
fn percent(text: &str) -> String {
    text.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-._".contains(&b) {
                char::from(b).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

pub async fn download(State(app): State<Arc<App>>, Query(params): Query<Params>) -> Response {
    let Some(secret) = app.files.verify(&signed("get", &params)) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let Some(path) = app.files.resolve(params.r, &params.p) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Ok(file) = tokio::fs::File::open(&path).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Ok(meta) = file.metadata().await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if !meta.is_file() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let name = path
        .file_name()
        .map_or_else(|| "file".into(), |n| n.to_string_lossy().into_owned());
    (
        [
            // Always a download: a shared .html must never run as our page.
            (header::CONTENT_TYPE, "application/octet-stream".to_string()),
            (header::CONTENT_LENGTH, meta.len().to_string()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename*=UTF-8''{}", percent(&name)),
            ),
            (header::CACHE_CONTROL, "no-store".to_string()),
        ],
        // Disconnecting or unsharing also stops a transfer already running.
        Body::from_stream(
            ReaderStream::with_capacity(file, 256 * 1024)
                .take_while(move |_| std::future::ready(app.files.alive(&secret))),
        ),
    )
        .into_response()
}

pub async fn upload(
    State(app): State<Arc<App>>,
    Query(params): Query<Params>,
    request: Request,
) -> Response {
    let Some(secret) = app.files.verify(&signed("put", &params)) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let directory = app
        .files
        .resolve(params.r, &params.p)
        .filter(|d| d.is_dir());
    let (Some(directory), Some(name)) = (directory, safe_name(&params.name)) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let partial_path = free_path(&directory, &format!("{name}.t2part"));
    let Ok(mut file) = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&partial_path)
        .await
    else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let partial = Partial(partial_path);
    let mut stream = request.into_body().into_data_stream();
    let mut received = 0u64;
    let mut complete = true;
    while let Some(chunk) = stream.next().await {
        let Ok(chunk) = chunk else {
            complete = false;
            break;
        };
        received += chunk.len() as u64;
        if received > MAX_UPLOAD
            || !app.files.alive(&secret)
            || file.write_all(&chunk).await.is_err()
        {
            complete = false;
            break;
        }
    }
    complete = complete && file.flush().await.is_ok();
    drop(file);
    if complete {
        // Another writer may take the name first: then try the next one.
        for _ in 0..100 {
            let target = free_path(&directory, &name);
            if move_new(&partial.0, &target) {
                crate::logfile::line(&format!("file received: {received} bytes"));
                let saved = target.file_name().map(|n| n.to_string_lossy());
                return Json(json!({"name": saved})).into_response();
            }
        }
    }
    StatusCode::INTERNAL_SERVER_ERROR.into_response()
}
#[cfg(test)]
mod tests {
    use super::{free_path, move_new, safe_name, unix_now, Files, Signed};
    use std::{fs, path::PathBuf, process::Command};

    /// A fake user folder: shared Downloads, private things around it.
    fn sandbox(tag: &str) -> (PathBuf, Files) {
        let home = std::env::temp_dir().join(format!("t2files-{tag}-{}", std::process::id()));
        for dir in ["Downloads/sub", "AppData/Local/T2Remote", ".ssh", "Documents"] {
            fs::create_dir_all(home.join(dir)).unwrap();
        }
        for file in [
            "Downloads/a.txt",
            "Downloads/sub/b.txt",
            "Documents/secret.txt",
            "AppData/Local/T2Remote/ca-key.pem",
            ".ssh/id_rsa",
        ] {
            fs::write(home.join(file), "x").unwrap();
        }
        let data = home.join("AppData/Local/T2Remote");
        let files = Files::load(&data, Some(home.clone()), Some(home.join("Downloads")));
        (home, files)
    }

    fn junction(link: PathBuf, target: PathBuf) {
        // mklink does not accept forward slashes.
        let windows = |p: PathBuf| p.to_string_lossy().replace('/', "\\");
        let ok = Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(windows(link))
            .arg(windows(target))
            .output()
            .unwrap()
            .status
            .success();
        assert!(ok, "could not create a junction");
    }

    #[test]
    fn stays_inside_the_shared_folder() {
        let (home, files) = sandbox("inside");
        assert!(files.resolve(0, "a.txt").is_some());
        assert!(files.resolve(0, "sub/b.txt").is_some());
        for bad in [
            "../Documents/secret.txt",
            "sub/../../Documents/secret.txt",
            "..\\Documents\\secret.txt",
            "sub\\b.txt",
            "C:/Windows/win.ini",
            "a.txt::$DATA",
            "a.txt.",
            "sub /b.txt",
        ] {
            assert!(files.resolve(0, bad).is_none(), "{bad} must be refused");
        }
        assert!(files.resolve(1, "").is_none(), "no such folder");
        junction(home.join("Downloads/way-out"), home.join("Documents"));
        assert!(files.resolve(0, "way-out/secret.txt").is_none());
        let names: Vec<_> = files.list(0, "").unwrap();
        assert!(names.iter().all(|e| e["name"] != "way-out"));
    }

    #[test]
    fn user_folder_hides_private_data() {
        let (home, files) = sandbox("home");
        files.toggle_home();
        assert!(files.resolve(1, "Documents/secret.txt").is_some());
        for bad in [
            "AppData",
            "appdata/Local/T2Remote/ca-key.pem",
            "AppData/Local",
            ".ssh/id_rsa",
        ] {
            assert!(files.resolve(1, bad).is_none(), "{bad} must be refused");
        }
        junction(home.join("shortcut"), home.join("AppData/Local"));
        assert!(files.resolve(1, "shortcut/T2Remote/ca-key.pem").is_none());
        let list = files.list(1, "").unwrap();
        let names: Vec<_> = list.iter().map(|e| e["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["Documents", "Downloads"]);
        // The same folder added with the picker must not open the dot folders.
        files.add_folder(home.clone());
        assert!(files.resolve(1, "Documents/secret.txt").is_some());
        assert!(files.resolve(1, ".ssh/id_rsa").is_none());
    }

    #[test]
    fn upload_names_are_harmless() {
        assert_eq!(safe_name("사진 1.jpg").as_deref(), Some("사진 1.jpg"));
        assert_eq!(safe_name("../../evil.exe").as_deref(), Some("evil.exe"));
        assert_eq!(safe_name("a\\b\\c.txt").as_deref(), Some("c.txt"));
        assert_eq!(safe_name("x:y?.txt").as_deref(), Some("x_y_.txt"));
        assert_eq!(safe_name("CON.txt").as_deref(), Some("_CON.txt"));
        assert_eq!(safe_name("com1").as_deref(), Some("_com1"));
        assert_eq!(safe_name(".bashrc").as_deref(), Some("_.bashrc"));
        assert_eq!(safe_name("name. . ").as_deref(), Some("name"));
        assert_eq!(safe_name(".."), None);
        assert_eq!(safe_name(""), None);
        let (home, _files) = sandbox("names");
        let next = free_path(&home.join("Downloads"), "a.txt");
        assert_eq!(next.file_name().unwrap(), "a (1).txt");
    }

    /// Signs like the browser does.
    fn sign(secret: &str, request: &Signed) -> String {
        let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, secret.as_bytes());
        ring::hmac::sign(&key, request.message().as_bytes())
            .as_ref()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    #[test]
    fn requests_must_be_signed_for_what_they_do() {
        let (_home, files) = sandbox("signed");
        let secret = files.issue();
        let request = |action: &'static str, path: &'static str, expires: u64| Signed {
            action,
            root: 0,
            path,
            name: "",
            expires,
            nonce: "",
            signature: "",
        };
        let soon = unix_now() + 60;
        let signature = sign(&secret, &request("get", "a.txt", soon));
        let with = |mut r: Signed<'static>, s: &str| {
            r.signature = Box::leak(s.to_string().into_boxed_str());
            files.verify(&r).is_some()
        };
        assert!(with(request("get", "a.txt", soon), &signature));
        // A captured link is good for that file only, not for anything else.
        assert!(!with(request("get", "sub/b.txt", soon), &signature));
        assert!(!with(request("put", "a.txt", soon), &signature));
        assert!(!with(request("list", "a.txt", soon), &signature));
        let old = unix_now() - 1;
        assert!(!with(request("get", "a.txt", old), &sign(&secret, &request("get", "a.txt", old))));
        // An upload cannot be replayed.
        let upload = sign(&secret, &request("put", "", soon));
        assert!(with(request("put", "", soon), &upload));
        assert!(!with(request("put", "", soon), &upload));
        // Nor by changing the letter case of the signature.
        assert!(!with(request("put", "", soon), &upload.to_uppercase()));
        files.revoke();
        assert!(!with(request("get", "a.txt", soon), &signature));
        assert!(!files.alive(&secret));
    }

    #[test]
    fn a_finished_upload_never_replaces_a_file() {
        let (home, _files) = sandbox("move");
        let folder = home.join("Downloads");
        fs::write(folder.join("new.part"), "new").unwrap();
        assert!(!move_new(&folder.join("new.part"), &folder.join("a.txt")));
        assert_eq!(fs::read_to_string(folder.join("a.txt")).unwrap(), "x");
        assert!(move_new(&folder.join("new.part"), &folder.join("b.txt")));
    }
}
