//! `GOCACHEPROG="giant cache gocacheprog"`: go's build cache kept in giant's
//! store, so compiled packages are shared through the remote cache like task
//! results. The protocol is JSON lines over stdin and stdout; go computes the
//! keys, and we only store and fetch. See `go doc cmd/go/internal/cacheprog`.

use crate::cache::{ActionResult, OutputFile, Store};
use crate::relpath::RelPath;
use anyhow::{Context, Result};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD as B64, URL_SAFE_NO_PAD as PATH_SAFE};
use serde::Deserialize;
use serde_json::{Value, json};
use std::io::{BufRead, Write};
use std::sync::{Arc, Mutex};

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Request {
    #[serde(rename = "ID")]
    id: i64,
    command: String,
    /// Base64, as go encodes `[]byte`.
    #[serde(rename = "ActionID", default)]
    action_id: String,
    #[serde(rename = "OutputID", default)]
    output_id: String,
    #[serde(default)]
    body_size: u64,
}

pub fn serve(store: Arc<Store>) -> Result<i32> {
    let out = Arc::new(Mutex::new(std::io::stdout()));
    let send = |out: &Mutex<std::io::Stdout>, v: Value| {
        let mut o = out.lock().unwrap_or_else(|e| e.into_inner());
        let _ = writeln!(o, "{v}").and_then(|()| o.flush());
    };
    send(&out, json!({ "ID": 0, "KnownCommands": ["get", "put", "close"] }));

    let mut lines = std::io::stdin().lock().lines();
    let mut pending = Vec::new();
    while let Some(line) = lines.next() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let req: Request = serde_json::from_str(&line).context("bad request from go")?;
        if req.command == "close" {
            pending.into_iter().for_each(|h: std::thread::JoinHandle<()>| drop(h.join()));
            send(&out, json!({ "ID": req.id }));
            return Ok(0);
        }
        // A put's body follows on its own line, as a base64 JSON string.
        let body = match req.body_size {
            0 => Vec::new(),
            _ => {
                let line = lines
                    .find(|l| l.as_ref().map_or(true, |l| !l.trim().is_empty()))
                    .context("put without a body")??;
                B64.decode(serde_json::from_str::<String>(&line)?)?
            }
        };
        let (store, out) = (store.clone(), out.clone());
        pending.push(std::thread::spawn(move || {
            let id = req.id;
            let mut reply = handle(&store, req, &body).unwrap_or_else(|e| json!({ "Err": format!("{e:#}") }));
            reply["ID"] = id.into();
            send(&out, reply);
        }));
        pending.retain(|h| !h.is_finished());
    }
    Ok(0)
}

fn handle(store: &Store, req: Request, body: &[u8]) -> Result<Value> {
    // Hashed with a prefix: a hex key like a task's, but never the same as one.
    let key = crate::files::hash_bytes(&[b"go\0".as_slice(), &B64.decode(&req.action_id)?].concat());
    match req.command.as_str() {
        "get" => {
            let output = store.get_action(&key).and_then(|r| r.outputs.into_iter().next());
            let found = output.and_then(|o| Some((PATH_SAFE.decode(o.path.as_str()).ok()?, o)));
            Ok(match found {
                Some((id, o)) => json!({
                    "OutputID": B64.encode(id),
                    "Size": o.size,
                    "DiskPath": store.blob_path(&o.hash),
                }),
                None => json!({ "Miss": true }),
            })
        }
        "put" => {
            let hash = store.put_bytes(body)?;
            // The output ID goes where a task's output path would, in a form that
            // passes as one.
            let path = RelPath::parse(&PATH_SAFE.encode(B64.decode(&req.output_id)?))?;
            let output =
                OutputFile { path, hash: hash.clone(), size: body.len() as u64, executable: false, link: None };
            store.put_action(&key, &ActionResult { outputs: vec![output], log: None, duration_ms: 0 })?;
            Ok(json!({ "DiskPath": store.blob_path(&hash) }))
        }
        other => anyhow::bail!("unknown command `{other}`"),
    }
}
