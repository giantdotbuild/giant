//! `giant cache serve`: a small HTTP server for a shared remote cache.
//!
//! It speaks the same layout the client uses (`GET`/`PUT` of `ac/<aa>/<key>.json`
//! and `cas/<aa>/<hash>`), verifies blob hashes on upload, and optionally
//! requires bearer tokens: one for reading and writing, one for reading only.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use anyhow::{Context, Result};

use crate::files;

const MAX_BODY: u64 = 4 << 30;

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
        ["cas", shard, name] => hex(shard) && hex(name) && name.starts_with(shard),
        ["ac", shard, name] => hex(shard) && name.strip_suffix(".json").is_some_and(|n| hex(n) && n.starts_with(shard)),
        // sccache's WebDAV backend, with `SCCACHE_WEBDAV_ENDPOINT=<server>/sccache`.
        ["sccache", ".sccache_check"] => true,
        ["sccache", a, b, c, name] => {
            [a, b, c].iter().all(|s| s.len() == 1) && hex(name) && name.starts_with(&format!("{a}{b}{c}"))
        }
        _ => false,
    }
}

struct Request {
    method: String,
    path: String,
    auth: Option<String>,
    body: Vec<u8>,
}

fn read_request(stream: &TcpStream) -> Result<Request> {
    let mut r = BufReader::new(stream);
    let mut line = String::new();
    r.read_line(&mut line)?;
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_string();
    let path = parts.next().unwrap_or_default().trim_start_matches('/').to_string();
    let mut len = 0u64;
    let mut auth = None;
    loop {
        let mut h = String::new();
        if r.read_line(&mut h)? == 0 || h.trim().is_empty() {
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
    let mut body = Vec::with_capacity(len as usize);
    r.take(len).read_to_end(&mut body)?;
    Ok(Request { method, path, auth, body })
}

fn respond(mut stream: &TcpStream, status: &str, body: &[u8]) -> Result<()> {
    write!(stream, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len())?;
    stream.write_all(body)?;
    Ok(())
}

fn handle(stream: TcpStream, dir: &Path, tokens: &Tokens) -> Result<()> {
    let req = read_request(&stream)?;
    let sent = |t: &Option<String>| t.as_ref().is_some_and(|t| req.auth.as_deref() == Some(&format!("Bearer {t}")));
    let can_write = tokens.write.is_none() || sent(&tokens.write);
    let can_read = can_write || sent(&tokens.read);
    let allowed = if req.method == "PUT" { can_write } else { can_read };
    if !allowed {
        return respond(&stream, "401 Unauthorized", b"");
    }
    if !valid_path(&req.path) {
        return respond(&stream, "404 Not Found", b"");
    }
    let file = dir.join(&req.path);
    match req.method.as_str() {
        "GET" | "HEAD" => match std::fs::read(&file) {
            Ok(bytes) if req.method == "GET" => {
                // The mtime records the last use, for `giant cache gc --dir`.
                let _ =
                    std::fs::File::options().write(true).open(&file).and_then(|f| f.set_modified(SystemTime::now()));
                respond(&stream, "200 OK", &bytes)
            }
            Ok(_) => respond(&stream, "200 OK", b""),
            Err(_) => respond(&stream, "404 Not Found", b""),
        },
        "PUT" => {
            if let Some(name) = req.path.strip_prefix("cas/").and_then(|p| p.split('/').nth(1))
                && files::hash_bytes(&req.body) != name
            {
                return respond(&stream, "400 Bad Request", b"hash mismatch");
            }
            files::write_atomic(&file, &req.body)?;
            respond(&stream, "201 Created", b"")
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
        assert!(!valid_path("ac/ab/ab12"));
        assert!(!valid_path("other/ab/ab"));
        assert!(valid_path("sccache/b/e/f/bef611"));
        assert!(valid_path("sccache/.sccache_check"));
        assert!(!valid_path("sccache/b/e/f/abc"));
        assert!(!valid_path("sccache/b/e/../bef"));
    }
}
