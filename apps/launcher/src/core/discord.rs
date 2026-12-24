// SPDX-License-Identifier: GPL-3.0-or-later
//! Discord rich presence over Discord's local IPC pipe. Off unless the player
//! turns it on and supplies an application ID; nothing is sent over the network
//! by the launcher itself, and nothing at all while the setting is off.

use std::io::{Read, Write};
use std::time::Duration;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(3);

#[cfg(windows)]
use std::os::windows::io::AsRawHandle;
#[cfg(windows)]
use std::time::Instant;

/// One IPC frame: opcode and length (little-endian u32 each), then JSON.
pub fn frame(opcode: u32, json: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + json.len());
    out.extend_from_slice(&opcode.to_le_bytes());
    out.extend_from_slice(&(json.len() as u32).to_le_bytes());
    out.extend_from_slice(json.as_bytes());
    out
}

pub fn read_frame(stream: &mut (impl Read + ?Sized)) -> std::io::Result<(u32, String)> {
    let mut head = [0u8; 8];
    stream.read_exact(&mut head)?;
    let len = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as usize;
    if len > 1 << 20 {
        return Err(std::io::Error::other("frame too large"));
    }
    let mut body = vec![0u8; len];
    stream.read_exact(&mut body)?;
    Ok((
        u32::from_le_bytes([head[0], head[1], head[2], head[3]]),
        String::from_utf8_lossy(&body).into_owned(),
    ))
}

#[cfg(any(windows, test))]
fn read_exact_until<R, P>(
    reader: &mut R,
    mut dst: &mut [u8],
    deadline: std::time::Instant,
    mut available: P,
) -> std::io::Result<()>
where
    R: Read + ?Sized,
    P: FnMut() -> std::io::Result<u32>,
{
    while !dst.is_empty() {
        let now = std::time::Instant::now();
        if now >= deadline {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "Discord IPC handshake timed out",
            ));
        }
        let count = available()? as usize;
        if count == 0 {
            let now = std::time::Instant::now();
            if now >= deadline {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "Discord IPC handshake timed out",
                ));
            }
            std::thread::sleep((deadline - now).min(std::time::Duration::from_millis(5)));
            continue;
        }
        let to_read = count.min(dst.len());
        let read = reader.read(&mut dst[..to_read])?;
        if read == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "Discord IPC closed during handshake",
            ));
        }
        dst = &mut dst[read..];
    }
    Ok(())
}

#[cfg(windows)]
fn peek_pipe_bytes(handle: std::os::windows::io::RawHandle) -> std::io::Result<u32> {
    let mut available = 0u32;
    // SAFETY: handle is borrowed from the live File owned by WindowsPipe; null buffer and size zero request only the available-byte count.
    let ok = unsafe {
        windows_sys::Win32::System::Pipes::PeekNamedPipe(
            handle,
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            &mut available,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(available)
    }
}

#[cfg(windows)]
fn read_frame_with_timeout(
    stream: &mut std::fs::File,
    timeout: Duration,
) -> std::io::Result<(u32, String)> {
    let deadline = Instant::now() + timeout;
    let handle = stream.as_raw_handle();
    let mut available = || peek_pipe_bytes(handle);
    let mut head = [0u8; 8];
    read_exact_until(stream, &mut head, deadline, &mut available)?;
    let len = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as usize;
    if len > 1 << 20 {
        return Err(std::io::Error::other("frame too large"));
    }
    let mut body = vec![0u8; len];
    read_exact_until(stream, &mut body, deadline, &mut available)?;
    Ok((
        u32::from_le_bytes([head[0], head[1], head[2], head[3]]),
        String::from_utf8_lossy(&body).into_owned(),
    ))
}

/// A Discord application ID is a decimal snowflake.
pub fn valid_client_id(id: &str) -> bool {
    (15..=22).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit())
}

pub fn handshake_json(client_id: &str) -> String {
    serde_json::json!({ "v": 1, "client_id": client_id }).to_string()
}

/// `details`/`state` are the two text lines; `None` for `start_unix` clears the presence.
pub fn activity_json(
    pid: u32,
    details: &str,
    state: &str,
    start_unix: Option<u64>,
    nonce: u64,
) -> String {
    let activity = match start_unix {
        Some(start) => {
            serde_json::json!({ "details": details, "state": state, "timestamps": { "start": start } })
        }
        None => serde_json::Value::Null,
    };
    serde_json::json!({ "cmd": "SET_ACTIVITY", "args": { "pid": pid, "activity": activity }, "nonce": nonce.to_string() }).to_string()
}

trait Pipe: Read + Write + Send {
    fn read_handshake(&mut self) -> std::io::Result<(u32, String)> {
        read_frame(self)
    }
}

#[cfg(unix)]
impl Pipe for std::os::unix::net::UnixStream {}

#[cfg(windows)]
struct WindowsPipe(std::fs::File);

#[cfg(windows)]
impl Read for WindowsPipe {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.0.read(buf)
    }
}

#[cfg(windows)]
impl Write for WindowsPipe {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}

#[cfg(windows)]
impl Pipe for WindowsPipe {
    fn read_handshake(&mut self) -> std::io::Result<(u32, String)> {
        read_frame_with_timeout(&mut self.0, HANDSHAKE_TIMEOUT)
    }
}

pub struct Presence {
    pipe: Box<dyn Pipe>,
    nonce: u64,
}

impl Presence {
    #[cfg(windows)]
    fn open(slot: u32) -> std::io::Result<Box<dyn Pipe>> {
        let f = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(format!(r"\\.\pipe\discord-ipc-{slot}"))?;
        Ok(Box::new(WindowsPipe(f)))
    }

    #[cfg(unix)]
    fn open(slot: u32) -> std::io::Result<Box<dyn Pipe>> {
        let dirs = ["XDG_RUNTIME_DIR", "TMPDIR", "TMP", "TEMP"]
            .iter()
            .filter_map(|v| std::env::var_os(v))
            .map(std::path::PathBuf::from)
            .chain([std::path::PathBuf::from("/tmp")]);
        let mut last = std::io::Error::other("no Discord pipe");
        for dir in dirs {
            for sub in ["", "app/com.discordapp.Discord", "snap.discord"] {
                match std::os::unix::net::UnixStream::connect(
                    dir.join(sub).join(format!("discord-ipc-{slot}")),
                ) {
                    Ok(s) => {
                        s.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
                        return Ok(Box::new(s));
                    }
                    Err(e) => last = e,
                }
            }
        }
        Err(last)
    }

    /// Connects to a running Discord client. Fails quietly when there is none.
    pub fn connect(client_id: &str) -> Result<Presence, String> {
        if !valid_client_id(client_id) {
            return Err(
                "Rich presence needs a Discord application ID (digits only) in Settings.".into(),
            );
        }
        let mut pipe = (0..10)
            .find_map(|slot| Self::open(slot).ok())
            .ok_or("Discord is not running.")?;
        Self::over(&mut *pipe, client_id)?;
        Ok(Presence { pipe, nonce: 0 })
    }

    fn over(pipe: &mut dyn Pipe, client_id: &str) -> Result<(), String> {
        let io = |e: std::io::Error| format!("Discord did not answer: {e}");
        pipe.write_all(&frame(0, &handshake_json(client_id)))
            .map_err(io)?;
        pipe.flush().map_err(io)?;
        let (op, body) = pipe.read_handshake().map_err(io)?;
        if op == 2 {
            return Err(format!("Discord refused the application ID: {body}"));
        }
        Ok(())
    }

    fn send(&mut self, json: &str) -> Result<(), String> {
        self.pipe
            .write_all(&frame(1, json))
            .and_then(|_| self.pipe.flush())
            .map_err(|e| format!("Discord went away: {e}"))
    }

    pub fn set(&mut self, details: &str, state: &str, start_unix: u64) -> Result<(), String> {
        self.nonce += 1;
        let json = activity_json(
            std::process::id(),
            details,
            state,
            Some(start_unix),
            self.nonce,
        );
        self.send(&json)
    }

    pub fn clear(&mut self) -> Result<(), String> {
        self.nonce += 1;
        let json = activity_json(std::process::id(), "", "", None, self.nonce);
        self.send(&json)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_exact_until_consumes_available_pipe_bytes() {
        let mut reader = std::io::Cursor::new(b"discord".to_vec());
        let mut bytes = [0u8; 7];
        let mut calls = 0;
        read_exact_until(
            &mut reader,
            &mut bytes,
            std::time::Instant::now() + std::time::Duration::from_secs(60),
            || {
                calls += 1;
                Ok(if calls == 1 { 3 } else { 4 })
            },
        )
        .unwrap();
        assert_eq!(&bytes, b"discord");
        assert_eq!(calls, 2);
    }

    #[test]
    fn read_exact_until_times_out_when_no_pipe_bytes_arrive() {
        let mut reader = std::io::Cursor::new(Vec::<u8>::new());
        let mut bytes = [0u8; 1];
        let err = read_exact_until(&mut reader, &mut bytes, std::time::Instant::now(), || Ok(0))
            .unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::TimedOut);
    }

    #[test]
    fn frames_are_opcode_length_json() {
        let f = frame(1, "{}");
        assert_eq!(f, [1, 0, 0, 0, 2, 0, 0, 0, b'{', b'}']);
        let (op, body) = read_frame(&mut &f[..]).unwrap();
        assert_eq!((op, body.as_str()), (1, "{}"));
        assert!(
            read_frame(&mut &[1u8, 0, 0, 0, 255, 255, 255, 255][..]).is_err(),
            "a huge length is refused"
        );
        assert!(read_frame(&mut &f[..5]).is_err());
    }

    #[test]
    fn builds_handshake_and_activity() {
        let h: serde_json::Value =
            serde_json::from_str(&handshake_json("123456789012345678")).unwrap();
        assert_eq!(
            (h["v"].as_i64(), h["client_id"].as_str()),
            (Some(1), Some("123456789012345678"))
        );
        let a: serde_json::Value = serde_json::from_str(&activity_json(
            42,
            "Playing with LARP",
            "Series X",
            Some(1000),
            7,
        ))
        .unwrap();
        assert_eq!(a["cmd"], "SET_ACTIVITY");
        assert_eq!(a["args"]["pid"], 42);
        assert_eq!(a["args"]["activity"]["details"], "Playing with LARP");
        assert_eq!(a["args"]["activity"]["timestamps"]["start"], 1000);
        assert_eq!(a["nonce"], "7");
        let clear: serde_json::Value =
            serde_json::from_str(&activity_json(42, "", "", None, 8)).unwrap();
        assert!(clear["args"]["activity"].is_null());
    }

    #[test]
    fn needs_a_real_application_id() {
        assert!(valid_client_id("123456789012345678"));
        for bad in ["", "123", "12345678901234567x", "123456789012345678901234"] {
            assert!(!valid_client_id(bad), "{bad}");
        }
        assert!(
            Presence::connect("")
                .err()
                .unwrap()
                .contains("application ID")
        );
    }

    /// The handshake against a stand-in for the Discord client (an in-memory pipe).
    #[test]
    fn handshake_reads_the_clients_answer() {
        struct Fake {
            reply: std::io::Cursor<Vec<u8>>,
            sent: Vec<u8>,
        }
        impl Read for Fake {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                self.reply.read(buf)
            }
        }
        impl Write for Fake {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.sent.extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        impl Pipe for Fake {}
        let mut ok = Fake {
            reply: std::io::Cursor::new(frame(1, r#"{"evt":"READY"}"#)),
            sent: Vec::new(),
        };
        Presence::over(&mut ok, "123456789012345678").unwrap();
        let (op, body) = read_frame(&mut &ok.sent[..]).unwrap();
        assert_eq!(op, 0);
        assert!(body.contains("\"client_id\":\"123456789012345678\""));
        let mut refused = Fake {
            reply: std::io::Cursor::new(frame(2, r#"{"code":4000,"message":"Invalid Client ID"}"#)),
            sent: Vec::new(),
        };
        assert!(
            Presence::over(&mut refused, "123456789012345678")
                .unwrap_err()
                .contains("Invalid Client ID")
        );
        let mut silent = Fake {
            reply: std::io::Cursor::new(Vec::new()),
            sent: Vec::new(),
        };
        assert!(
            Presence::over(&mut silent, "123456789012345678")
                .unwrap_err()
                .contains("did not answer")
        );
    }
}
