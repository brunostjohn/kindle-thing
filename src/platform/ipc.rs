use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    time::Duration,
};
use uuid::Uuid;

use super::replace_file;

#[cfg_attr(feature = "fake-ui", allow(dead_code))]
pub(super) const INSTANCE_IPC_FILE: &str = "app.ipc";
#[cfg_attr(feature = "fake-ui", allow(dead_code))]
const MAX_IPC_BYTES: u64 = 4 * 1024 * 1024;

#[cfg_attr(feature = "fake-ui", allow(dead_code))]
#[derive(Deserialize, Serialize)]
pub(super) struct InstanceMessage {
    pub(super) token: String,
    pub(super) paths: Vec<PathBuf>,
}

#[cfg_attr(feature = "fake-ui", allow(dead_code))]
pub struct InstanceIpcGuard {
    path: PathBuf,
}

impl Drop for InstanceIpcGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Listen on an ephemeral loopback port so a second launch (or CLI invocation while already open)
/// activates the existing window and forwards any file/folder paths to import.
#[cfg_attr(feature = "fake-ui", allow(dead_code))]
pub fn start_instance_ipc(
    root: &Path,
    incoming: async_channel::Sender<Vec<PathBuf>>,
) -> Option<InstanceIpcGuard> {
    let listener = TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)).ok()?;
    let port = listener.local_addr().ok()?.port();
    let token = Uuid::new_v4().to_string();
    let ipc_path = root.join(INSTANCE_IPC_FILE);
    let tmp_path = root.join(format!("{INSTANCE_IPC_FILE}.tmp"));
    let contents = format!("{port}\n{token}\n");

    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp_path)
            .ok()?;
        file.write_all(contents.as_bytes()).ok()?;
    }
    #[cfg(not(unix))]
    {
        fs::write(&tmp_path, contents.as_bytes()).ok()?;
    }
    replace_file(&tmp_path, &ipc_path).ok()?;

    let _ = std::thread::Builder::new()
        .name("kindle-thing-ipc".into())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                let mut reader = BufReader::new((&stream).take(MAX_IPC_BYTES));
                let mut line = String::new();
                if reader.read_line(&mut line).is_ok()
                    && let Ok(msg) = serde_json::from_str::<InstanceMessage>(&line)
                    && msg.token == token
                {
                    let _ = incoming.send_blocking(msg.paths);
                    let mut writer = stream;
                    let _ = writer.write_all(b"ok\n");
                }
            }
        });

    Some(InstanceIpcGuard { path: ipc_path })
}

/// Forward CLI arguments (or an empty wake signal) to an already-running instance.
#[cfg_attr(feature = "fake-ui", allow(dead_code))]
pub fn notify_running_instance(root: &Path, paths: &[PathBuf]) -> bool {
    let Ok(raw) = fs::read_to_string(root.join(INSTANCE_IPC_FILE)) else {
        return false;
    };
    let mut lines = raw.lines();
    let Some(port) = lines.next().and_then(|s| s.trim().parse::<u16>().ok()) else {
        return false;
    };
    let Some(token) = lines.next().map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(500)) else {
        return false;
    };
    let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
    let Ok(payload) = serde_json::to_string(&InstanceMessage {
        token: token.to_owned(),
        paths: paths.to_vec(),
    }) else {
        return false;
    };
    if stream.write_all(payload.as_bytes()).is_err() || stream.write_all(b"\n").is_err() {
        return false;
    }
    let _ = stream.flush();
    let mut ack = [0u8; 8];
    matches!(stream.read(&mut ack), Ok(n) if n > 0)
}
