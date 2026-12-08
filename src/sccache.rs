//! sccache's server as a child of the run, so Rust compiles share giant's
//! remote cache, and no daemon outlives giant. On with `[workspace.cache]
//! compilers`; tasks get sccache as the Rust wrapper and CMake's compiler
//! launcher, and the server's port.

use crate::workspace::Workspace;
use std::collections::BTreeMap;
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

pub struct Server {
    child: Child,
    /// For the tasks: the wrapper and where its server is.
    pub env: BTreeMap<String, String>,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Start the server if `compilers` is on, there's a remote, `sccache` is on
/// the PATH and no other wrapper is set. Problems turn it off with a warning;
/// the build itself runs either way.
pub fn start(ws: &Workspace) -> Option<Server> {
    let store = ws.store();
    let (remote, upload) = store.remote().filter(|_| ws.compilers_on())?;
    if std::env::var_os("RUSTC_WRAPPER").is_some() || !crate::files::on_path("sccache") {
        return None;
    }
    let port = TcpListener::bind("127.0.0.1:0").and_then(|l| l.local_addr()).ok()?.port().to_string();
    let addr = format!("127.0.0.1:{port}");
    let root = ws.root.to_string_lossy().to_string();
    let shared = [("SCCACHE_SERVER_PORT", port), ("SCCACHE_BASEDIRS", root), ("SCCACHE_ALLOW_INCREMENTAL", "1".into())];

    let (level, backend) = backend(remote, upload);
    let mut vars: BTreeMap<&str, String> = backend.into_iter().collect();
    // Local disk first, so laptops hit without the network. sccache needs its
    // directory named for that; `giant cache gc` trims it with the rest.
    vars.insert("SCCACHE_MULTILEVEL_CHAIN", format!("disk,{level}"));
    vars.insert("SCCACHE_DIR", store.dir().join("sccache").to_string_lossy().into_owned());
    // Cache settings already in the environment win.
    vars.retain(|k, _| std::env::var_os(k).is_none());
    vars.extend([
        // Unreachable remotes count as errors in sccache's stats instead of
        // stopping the server, and startup skips a round trip.
        ("SCCACHE_SKIP_CACHE_CHECK", "1".into()),
        ("SCCACHE_IDLE_TIMEOUT", "0".into()),
        ("SCCACHE_NO_DAEMON", "1".into()),
        ("SCCACHE_START_SERVER", "1".into()),
    ]);
    vars.extend(shared.clone());

    let mut cmd = Command::new("sccache");
    cmd.envs(&vars).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    die_with_parent(&mut cmd);
    let child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return warn(&format!("can't start sccache: {e}")),
    };
    let mut env: BTreeMap<String, String> = shared.into_iter().map(|(k, v)| (k.to_string(), v)).collect();
    // CMake reads its launchers from the environment; Meson finds sccache itself.
    for var in ["RUSTC_WRAPPER", "CMAKE_C_COMPILER_LAUNCHER", "CMAKE_CXX_COMPILER_LAUNCHER"] {
        if std::env::var_os(var).is_none() {
            env.insert(var.into(), "sccache".into());
        }
    }
    let mut server = Server { child, env };
    let deadline = Instant::now() + Duration::from_secs(5);
    while TcpStream::connect(&addr).is_err() {
        if Instant::now() > deadline || server.child.try_wait().ok().flatten().is_some() {
            return warn("sccache's server didn't start");
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    Some(server)
}

/// sccache's level name and its settings for giant's remote.
fn backend(remote: &str, upload: bool) -> (&'static str, Vec<(&'static str, String)>) {
    let Some(rest) = remote.strip_prefix("s3://") else {
        let mut env = vec![
            ("SCCACHE_WEBDAV_ENDPOINT", format!("{}/sccache", remote.trim_end_matches('/'))),
            ("SCCACHE_WEBDAV_DISABLE_CREATE_DIR", "true".into()),
        ];
        env.extend(std::env::var("GIANT_CACHE_TOKEN").ok().map(|t| ("SCCACHE_WEBDAV_TOKEN", t)));
        if !upload {
            env.push(("SCCACHE_WEBDAV_RW_MODE", "READ_ONLY".into()));
        }
        return ("webdav", env);
    };
    let (bucket, prefix) = rest.split_once('/').unwrap_or((rest, ""));
    let prefix = prefix.trim_matches('/');
    let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    let endpoint = var("AWS_ENDPOINT_URL");
    let region = var("AWS_REGION").or_else(|| var("AWS_DEFAULT_REGION"));
    let mut env = vec![
        ("SCCACHE_BUCKET", bucket.to_string()),
        ("SCCACHE_S3_KEY_PREFIX", if prefix.is_empty() { "sccache".into() } else { format!("{prefix}/sccache") }),
        ("SCCACHE_REGION", region.unwrap_or_else(|| if endpoint.is_some() { "auto" } else { "us-east-1" }.into())),
    ];
    if let Some(e) = endpoint {
        env.push(("SCCACHE_S3_USE_SSL", e.starts_with("https://").to_string()));
        env.push(("SCCACHE_ENDPOINT", e));
    }
    if !upload {
        env.push(("SCCACHE_S3_RW_MODE", "READ_ONLY".into()));
    }
    ("s3", env)
}

fn warn(msg: &str) -> Option<Server> {
    eprintln!("giant: warning: {msg}; compiling without it");
    None
}

/// If giant dies without dropping the server, the kernel stops it (Linux).
fn die_with_parent(cmd: &mut Command) {
    #[cfg(target_os = "linux")]
    unsafe {
        use std::os::unix::process::CommandExt;
        cmd.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        });
    }
    #[cfg(not(target_os = "linux"))]
    let _ = cmd;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backends() {
        let (level, env) = backend("http://cache:7878/", false);
        assert_eq!(level, "webdav");
        assert!(env.contains(&("SCCACHE_WEBDAV_ENDPOINT", "http://cache:7878/sccache".into())));
        assert!(env.contains(&("SCCACHE_WEBDAV_RW_MODE", "READ_ONLY".into())));
        let (level, env) = backend("s3://bucket/team/proj", true);
        assert_eq!(level, "s3");
        assert!(env.contains(&("SCCACHE_BUCKET", "bucket".into())));
        assert!(env.contains(&("SCCACHE_S3_KEY_PREFIX", "team/proj/sccache".into())));
        assert!(!env.iter().any(|(k, _)| *k == "SCCACHE_S3_RW_MODE"));
    }
}
