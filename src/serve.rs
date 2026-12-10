//! `giant cache serve`: a small HTTP server for a shared remote cache.
//!
//! It speaks the same layout the client uses (`GET`/`PUT` of `ac/<aa>/<key>.json`
//! and `cas/<aa>/<hash>.zst`), verifies blob hashes on upload, and optionally
//! requires bearer tokens: one for reading and writing, one for reading only.
//! It also holds sccache's entries and Gradle's HTTP build cache.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;

use crate::files;

const MAX_BODY: u64 = 4 << 30;
const MAX_LINE: u64 = 16 << 10;
const MAX_LINES: usize = 100;
/// A client that sends nothing for this long is dropped.
const TIMEOUT: Duration = Duration::from_secs(30);

/// Bearer tokens. Without `write`, anyone may read and write.
pub struct Tokens {
    pub write: Option<String>,
    pub read: Option<String>,
}

pub fn serve(addr: &str, dir: PathBuf, tokens: Tokens) -> Result<()> {
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let listener = TcpListener::bind(addr).with_context(|| format!("binding {addr}"))?;
    eprintln!("serving cache {} on http://{}", dir.display(), listener.local_addr()?);
    let state = Arc::new((dir, tokens));
    for conn in listener.incoming() {
        let Ok(stream) = conn else { continue };
        let state = state.clone();
        std::thread::spawn(move || {
            if let Err(e) = handle(stream, &state.0, &state.1) {
                eprintln!("giant cache: {e:#}");
            }
        });
    }
    Ok(())
}

/// Accept only the paths the client produces: no traversal, hex names.
fn valid_path(p: &str) -> bool {
    let segs: Vec<&str> = p.split('/').collect();
    let hex = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_hexdigit());
    match segs.as_slice() {
        // Compressed blobs are named `.zst`.
        ["cas", shard, name] => {
            let name = name.strip_suffix(".zst").unwrap_or(name);
            hex(shard) && hex(name) && name.starts_with(shard)
        }
        ["ac", shard, name] => hex(shard) && name.strip_suffix(".json").is_some_and(|n| hex(n) && n.starts_with(shard)),
        // sccache's WebDAV backend, with `SCCACHE_WEBDAV_ENDPOINT=<server>/sccache`.
        ["sccache", ".sccache_check"] => true,
        ["sccache", a, b, c, name] => {
            [a, b, c].iter().all(|s| s.len() == 1) && hex(name) && name.starts_with(&format!("{a}{b}{c}"))
        }
        // Gradle's HTTP build cache, with `url = "<server>/gradle/"`.
        ["gradle", key] => key.len() > 2 && hex(key),
        _ => false,
    }
}

struct Request<R> {
    method: String,
    path: String,
    auth: Option<String>,
    /// The rest of the stream, limited to Content-Length.
    body: std::io::Take<R>,
}

/// Reads the request line and headers; the body is left for after the checks.
fn read_head<R: BufRead>(mut r: R) -> Result<Request<R>> {
    let mut lines = 0;
    let mut line = |r: &mut R| -> Result<String> {
        lines += 1;
        anyhow::ensure!(lines <= MAX_LINES, "too many header lines");
        let mut l = String::new();
        r.by_ref().take(MAX_LINE).read_line(&mut l)?;
        anyhow::ensure!(l.ends_with('\n') || l.is_empty(), "header line too long");
        Ok(l)
    };
    let first = line(&mut r)?;
    let mut parts = first.split_whitespace();
    let method = parts.next().unwrap_or_default().to_string();
    let path = parts.next().unwrap_or_default().trim_start_matches('/').to_string();
    let mut len = 0u64;
    let mut auth = None;
    loop {
        let h = line(&mut r)?;
        if h.trim().is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            match k.trim().to_ascii_lowercase().as_str() {
                "content-length" => len = v.trim().parse().unwrap_or(0),
                "authorization" => auth = Some(v.trim().to_string()),
                _ => {}
            }
        }
    }
    anyhow::ensure!(len <= MAX_BODY, "body too large");
    Ok(Request { method, path, auth, body: r.take(len) })
}

fn respond(mut stream: &TcpStream, status: &str, body: &[u8]) -> Result<()> {
    write!(stream, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len())?;
    stream.write_all(body)?;
    Ok(())
}

fn handle(stream: TcpStream, dir: &Path, tokens: &Tokens) -> Result<()> {
    stream.set_read_timeout(Some(TIMEOUT))?;
    let mut req = read_head(BufReader::new(&stream))?;
    // Gradle can only send Basic auth, so there the token is the password.
    let password = req.auth.as_deref().and_then(|a| {
        let cred = String::from_utf8(B64.decode(a.strip_prefix("Basic ")?).ok()?).ok()?;
        Some(cred.split_once(':')?.1.to_string())
    });
    let sent = |t: &Option<String>| {
        t.as_ref()
            .is_some_and(|t| req.auth.as_deref() == Some(&format!("Bearer {t}")) || password.as_deref() == Some(t))
    };
    let can_write = tokens.write.is_none() || sent(&tokens.write);
    let can_read = can_write || sent(&tokens.read);
    let allowed = if req.method == "PUT" { can_write } else { can_read };
    if !allowed {
        return respond(&stream, "401 Unauthorized", b"");
    }
    if !valid_path(&req.path) {
        return respond(&stream, "404 Not Found", b"");
    }
    let file = match req.path.strip_prefix("gradle/") {
        Some(key) => dir.join("gradle").join(&key[..2]).join(key),
        None => dir.join(&req.path),
    };
    match req.method.as_str() {
        "GET" | "HEAD" => match std::fs::read(&file) {
            Ok(bytes) if req.method == "GET" => {
                files::touch(&file);
                respond(&stream, "200 OK", &bytes)
            }
            Ok(_) => respond(&stream, "200 OK", b""),
            Err(_) => respond(&stream, "404 Not Found", b""),
        },
        "PUT" => {
            let parent = file.parent().context("path has no parent")?;
            std::fs::create_dir_all(parent)?;
            let tmp = parent.join(format!(".tmp-{}-{}", std::process::id(), files::unique()));
            let stored = files::write_hashed(&mut req.body, &tmp).and_then(|hash| {
                let cas = req.path.strip_prefix("cas/").and_then(|p| p.split('/').nth(1));
                let ok = cas.is_none_or(|name| match name.strip_suffix(".zst") {
                    Some(name) => std::fs::File::open(&tmp)
                        .and_then(zstd::Decoder::new)
                        .and_then(files::hash_reader)
                        .is_ok_and(|h| h == name),
                    None => hash == name,
                });
                if ok {
                    std::fs::rename(&tmp, &file)?;
                }
                Ok(ok)
            });
            if !matches!(stored, Ok(true)) {
                let _ = std::fs::remove_file(&tmp);
            }
            match stored? {
                true => respond(&stream, "201 Created", b""),
                false => respond(&stream, "400 Bad Request", b"hash mismatch"),
            }
        }
        _ => respond(&stream, "405 Method Not Allowed", b""),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths() {
        assert!(valid_path("cas/ab/abcdef"));
        assert!(valid_path("ac/ab/ab12.json"));
        assert!(!valid_path("cas/ab/../../etc/passwd"));
        assert!(!valid_path("cas/ab/cd12"));
        assert!(valid_path("cas/ab/abcdef.zst"));
        assert!(!valid_path("cas/ab/abcdef.gz"));
        assert!(!valid_path("ac/ab/ab12"));
        assert!(!valid_path("other/ab/ab"));
        assert!(valid_path("sccache/b/e/f/bef611"));
        assert!(valid_path("sccache/.sccache_check"));
        assert!(!valid_path("sccache/b/e/f/abc"));
        assert!(!valid_path("sccache/b/e/../bef"));
        assert!(valid_path("gradle/0a1b2c3d4e5f"));
        assert!(!valid_path("gradle/../ac"));
        assert!(!valid_path("gradle/a"));
    }

    /// Sends `head` (and `body`) to `handle` over a real socket and returns the status line.
    fn exchange(dir: &Path, tokens: Tokens, head: &str, body: &[u8]) -> String {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut c = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let (s, _) = l.accept().unwrap();
        c.write_all(head.as_bytes()).unwrap();
        c.write_all(body).unwrap();
        let _ = handle(s, dir, &tokens);
        let mut out = String::new();
        let _ = BufReader::new(c).read_line(&mut out);
        out.trim().to_string()
    }

    #[test]
    fn requests() {
        let tmp = tempfile::tempdir().unwrap();
        let none = || Tokens { write: None, read: None };
        // Refused before the (never sent) 4 GB body is read.
        let locked = Tokens { write: Some("w".into()), read: None };
        let head = "PUT /cas/ab/ab HTTP/1.1\r\nContent-Length: 4000000000\r\n\r\n";
        assert_eq!(exchange(tmp.path(), locked, head, b""), "HTTP/1.1 401 Unauthorized");

        let hash = files::hash_bytes(b"hi");
        let put = |name: &str| format!("PUT /cas/{}/{name} HTTP/1.1\r\nContent-Length: 2\r\n\r\n", &name[..2]);
        let bad = format!("{}0", &hash[..63]);
        assert_eq!(exchange(tmp.path(), none(), &put(&bad), b"hi"), "HTTP/1.1 400 Bad Request");
        assert_eq!(exchange(tmp.path(), none(), &put(&hash), b"hi"), "HTTP/1.1 201 Created");
        let shard = tmp.path().join("cas").join(&hash[..2]);
        let names: Vec<_> = std::fs::read_dir(&shard).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names, [std::ffi::OsString::from(&hash)], "no temporary files left");

        // Compressed blobs are checked against the hash of what they hold.
        let zst = zstd::encode_all(&b"hi"[..], 3).unwrap();
        let put = |name: &str| {
            format!("PUT /cas/{}/{name}.zst HTTP/1.1\r\nContent-Length: {}\r\n\r\n", &name[..2], zst.len())
        };
        assert_eq!(exchange(tmp.path(), none(), &put(&bad), &zst), "HTTP/1.1 400 Bad Request");
        assert_eq!(exchange(tmp.path(), none(), &put(&hash), &zst), "HTTP/1.1 201 Created");
        assert_eq!(std::fs::read(shard.join(format!("{hash}.zst"))).unwrap(), zst);

        // Gradle's HTTP build cache: flat keys, stored in shards, and Basic auth with the token as password.
        let entry = "PUT /gradle/0a1b2c HTTP/1.1\r\nContent-Length: 2\r\n\r\n";
        assert_eq!(exchange(tmp.path(), none(), entry, b"hi"), "HTTP/1.1 201 Created");
        assert_eq!(std::fs::read(tmp.path().join("gradle/0a/0a1b2c")).unwrap(), b"hi");
        assert_eq!(exchange(tmp.path(), none(), "GET /gradle/0a1b2c HTTP/1.1\r\n\r\n", b""), "HTTP/1.1 200 OK");
        let basic =
            |cred: &str| format!("GET /gradle/0a1b2c HTTP/1.1\r\nAuthorization: Basic {}\r\n\r\n", B64.encode(cred));
        let locked = || Tokens { write: Some("w".into()), read: None };
        assert_eq!(exchange(tmp.path(), locked(), &basic("gradle:w"), b""), "HTTP/1.1 200 OK");
        assert_eq!(exchange(tmp.path(), locked(), &basic("gradle:nope"), b""), "HTTP/1.1 401 Unauthorized");

        let long = format!("GET /cas/ab/ab HTTP/1.1\r\nX: {}\r\n\r\n", "a".repeat(20_000));
        assert_eq!(exchange(tmp.path(), none(), &long, b""), "");
    }
}
